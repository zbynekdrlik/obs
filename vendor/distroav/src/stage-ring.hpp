/******************************************************************************
	obs#122 (camera-box#1569): a non-blocking GPU -> CPU readback for the low-priority
	NDI senders (the NDI Preview Output and the dedicated NDI filters).

	Before, each sender did this on the graphics thread every tick: gs_stage_texture into
	ONE stagesurface, gs_stagesurface_map of the same surface at once, and a full BGRA
	canvas memcpy out of the mapped buffer. On Linux/GL that is glGetTexImage into a PBO
	and glMapBuffer right after it: the map waits for the GPU copy, and the memcpy reads
	the mapped buffer on the graphics thread. On strih-snv (6 JPEG XS cams) that took
	the program render to 23 ms of its 33 ms budget, with spikes over it.

	The ring:
	- CB_STAGE_RING_SLOTS stagesurfaces. stage() puts this tick's frame into a FREE slot.
	- begin() maps only a slot staged at least CB_STAGE_RING_MIN_AGE ticks earlier (its
	  GPU copy is done, like libobs's own output ring), and hands the mapped buffer to the
	  ring's worker thread.
	- The worker hands the buffer on and marks the job done: to a cb_stage_sink (obs#163: a
	  synchronous sender reads it straight from the mapped buffer), or as a copy into a
	  video_output frame (video_output_lock_frame) for a sender that keeps the frame. A
	  later begin() unmaps the slot (the GL unmap needs the graphics context) and frees it.
	- No FREE slot (the worker is still copying or sending) = begin() returns false: the caller skips
	  this tick's frame (render included) and the ring counts it. The graphics thread never
	  waits for this branch (owner rule: a low-priority branch never locks the program).

	Threads: begin / stage / drain / destroy run on the graphics thread (inside the
	graphics context). The worker only touches the job, the video_output or the sink, and the
	counters.

	Include it after <obs.h> (graphics, video-io) and plugin-support.h (obs_log).
	The test harness (tests/vendored/tests/ndi_stage_ring_122.rs) defines
	CB_STAGE_RING_STUBS and supplies stub gs_* / video_output_* / os_gettime_ns.
******************************************************************************/

#pragma once

#include <atomic>
#include <chrono>
#include <condition_variable>
#include <cstdint>
#include <cstring>
#include <mutex>
#include <string>
#include <thread>

#ifndef CB_STAGE_RING_STUBS
#include <util/platform.h>
#include <util/threading.h>
#include <media-io/video-frame.h>
#endif

#define CB_STAGE_RING_SLOTS 3
#define CB_STAGE_RING_MIN_AGE 2
#define CB_STAGE_RING_LOG_SECONDS 10

/* One row-copy of a mapped stagesurface into a video frame: one memcpy when the strides
   match, else row by row (the shorter stride). */
static inline void cb_stage_ring_copy(uint8_t *dst, uint32_t dst_linesize, const uint8_t *src,
				      uint32_t src_linesize, uint32_t height)
{
	if (dst_linesize == src_linesize) {
		memcpy(dst, src, (size_t)dst_linesize * height);
		return;
	}
	const uint32_t row = dst_linesize < src_linesize ? dst_linesize : src_linesize;
	for (uint32_t i = 0; i < height; i++)
		memcpy(dst + (size_t)dst_linesize * i, src + (size_t)src_linesize * i, row);
}

/* obs#163: a sender that has read the frame when `send` returns. It runs on the ring's worker
   thread with the mapped buffer (BGRA rows of `linesize` bytes); the slot is unmapped after it. */
struct cb_stage_sink {
	void (*send)(void *param, const uint8_t *data, uint32_t linesize, uint64_t timestamp) = nullptr;
	void *param = nullptr;
};

class cb_stage_ring {
public:
	enum slot_state { SLOT_FREE, SLOT_STAGED, SLOT_MAPPED };

	cb_stage_ring() = default;
	cb_stage_ring(const cb_stage_ring &) = delete;
	cb_stage_ring &operator=(const cb_stage_ring &) = delete;
	~cb_stage_ring() { stop_worker(); }

	void set_name(const char *name) { name_ = name ? name : ""; }

	/* Graphics thread. (Re)creates the slots when the size or format changes; a change
	   drains the ring first. Returns false when a stagesurface could not be created. */
	bool resize(uint32_t width, uint32_t height, enum gs_color_format format)
	{
		if (width == width_ && height == height_ && format == format_ && slots_ok_)
			return slots_ok_;
		drain();
		destroy_slots();
		width_ = width;
		height_ = height;
		format_ = format;
		slots_ok_ = width && height;
#ifdef _WIN32
		/* A D3D11 device rebuild releases the staging textures; the worker must not be
		   reading a mapped one then. */
		if (!loss_registered_) {
			gs_device_loss loss = {};
			loss.device_loss_release = [](void *data) { static_cast<cb_stage_ring *>(data)->drain(); };
			loss.device_loss_rebuild = [](void *, void *) {};
			loss.data = this;
			gs_register_loss_callbacks(&loss);
			loss_registered_ = true;
		}
#endif
		for (auto &s : slot_) {
			s.surf = slots_ok_ ? gs_stagesurface_create(width, height, format) : nullptr;
			s.state = SLOT_FREE;
			if (!s.surf)
				slots_ok_ = false;
		}
		return slots_ok_;
	}

	/* Graphics thread, once per tick before the caller renders. Unmaps a slot the worker
	   has finished, maps the oldest slot old enough and hands it to the worker (a copy into
	   `out`), and logs the window line. Returns whether a FREE slot can take this tick's
	   frame; false = skip this tick (counted). */
	bool begin(video_t *out) { return begin_job(out, cb_stage_sink()); }

	/* obs#163: the same, but the worker calls `sink` with the mapped buffer: no copy. */
	bool begin(const cb_stage_sink &sink) { return begin_job(nullptr, sink); }

private:
	bool begin_job(video_t *out, const cb_stage_sink &sink)
	{
		tick_++;
		reap();
		if (slots_ok_ && (out || sink.send) && !job_busy())
			map_oldest(out, sink);
		log_window();
		if (!slots_ok_)
			return false;
		for (auto &s : slot_)
			if (s.state == SLOT_FREE)
				return true;
		skipped_busy_++;
		return false;
	}

public:
	/* Graphics thread, after begin() returned true and the caller rendered `tex`. */
	void stage(gs_texture_t *tex, uint64_t timestamp)
	{
		for (auto &s : slot_) {
			if (s.state != SLOT_FREE)
				continue;
			gs_stage_texture(s.surf, tex);
			s.state = SLOT_STAGED;
			s.tick = tick_;
			s.timestamp = timestamp;
			staged_++;
			return;
		}
	}

	/* Graphics thread. Waits for the worker's current copy or send, unmaps it, drops every
	   staged frame. Call it before the video_output or the sink's sender goes away. */
	void drain()
	{
		{
			std::unique_lock<std::mutex> lock(mutex_);
			done_cv_.wait(lock, [this] { return !job_.pending; });
			job_.done = false;
			job_.slot = -1;
		}
		for (auto &s : slot_) {
			if (s.state == SLOT_MAPPED)
				gs_stagesurface_unmap(s.surf);
			s.state = SLOT_FREE;
		}
	}

	/* Graphics thread, after the caller's render callback is gone. */
	void destroy()
	{
		drain();
		stop_worker();
#ifdef _WIN32
		if (loss_registered_) {
			gs_unregister_loss_callbacks(this);
			loss_registered_ = false;
		}
#endif
		destroy_slots();
		width_ = height_ = 0;
		slots_ok_ = false;
	}

	/* The worker holds a slot it has not copied or sent yet. */
	bool worker_busy()
	{
		std::lock_guard<std::mutex> lock(mutex_);
		return job_.pending;
	}

	slot_state state(int i) const { return slot_[i].state; }
	uint64_t staged() const { return staged_; }
	uint64_t sent() const { return sent_.load(); }
	uint64_t skipped_busy() const { return skipped_busy_; }
	uint64_t queue_full() const { return queue_full_.load(); }
	uint64_t map_fail() const { return map_fail_; }

private:
	struct slot {
		gs_stagesurf_t *surf = nullptr;
		slot_state state = SLOT_FREE;
		uint64_t tick = 0;
		uint64_t timestamp = 0;
	};
	struct job {
		bool pending = false; /* handed to the worker, not yet copied or sent */
		bool done = false;    /* copied or sent; begin() unmaps the slot */
		int slot = -1;
		const uint8_t *data = nullptr;
		uint32_t linesize = 0;
		uint32_t height = 0;
		uint64_t timestamp = 0;
		video_t *out = nullptr;
		cb_stage_sink sink; /* set = send from the mapped buffer, no copy into `out` */
	};

	bool job_busy()
	{
		std::lock_guard<std::mutex> lock(mutex_);
		return job_.pending || job_.done;
	}

	void reap()
	{
		int slot = -1;
		{
			std::lock_guard<std::mutex> lock(mutex_);
			if (job_.done) {
				slot = job_.slot;
				job_.done = false;
				job_.slot = -1;
			}
		}
		if (slot >= 0 && slot_[slot].state == SLOT_MAPPED) {
			gs_stagesurface_unmap(slot_[slot].surf);
			slot_[slot].state = SLOT_FREE;
		}
	}

	void map_oldest(video_t *out, const cb_stage_sink &sink)
	{
		int oldest = -1;
		for (int i = 0; i < CB_STAGE_RING_SLOTS; i++) {
			const slot &s = slot_[i];
			if (s.state == SLOT_STAGED && tick_ - s.tick >= CB_STAGE_RING_MIN_AGE &&
			    (oldest < 0 || s.tick < slot_[oldest].tick))
				oldest = i;
		}
		if (oldest < 0)
			return;
		slot &s = slot_[oldest];
		uint8_t *data = nullptr;
		uint32_t linesize = 0;
		const uint64_t t0 = os_gettime_ns();
		const bool mapped = gs_stagesurface_map(s.surf, &data, &linesize);
		const uint64_t map_ns = os_gettime_ns() - t0;
		if (map_ns > map_ns_max_)
			map_ns_max_ = map_ns;
		if (!mapped || !data) {
			map_fail_++;
			s.state = SLOT_FREE;
			return;
		}
		s.state = SLOT_MAPPED;
		start_worker();
		{
			std::lock_guard<std::mutex> lock(mutex_);
			job_.pending = true;
			job_.done = false;
			job_.slot = oldest;
			job_.data = data;
			job_.linesize = linesize;
			job_.height = height_;
			job_.timestamp = s.timestamp;
			job_.out = out;
			job_.sink = sink;
		}
		work_cv_.notify_one();
	}

	void start_worker()
	{
		if (worker_.joinable())
			return;
		quit_ = false;
		worker_ = std::thread([this] { worker_loop(); });
	}

	void stop_worker()
	{
		if (!worker_.joinable())
			return;
		{
			std::lock_guard<std::mutex> lock(mutex_);
			quit_ = true;
		}
		work_cv_.notify_one();
		worker_.join();
	}

	void worker_loop()
	{
#ifndef CB_STAGE_RING_STUBS
		/* else it keeps the graphics thread's name, and a profile counts it there */
		os_set_thread_name("ndi-readback");
#endif
		std::unique_lock<std::mutex> lock(mutex_);
		for (;;) {
			work_cv_.wait(lock, [this] { return quit_ || job_.pending; });
			if (job_.pending) {
				job j = job_;
				lock.unlock();
				const uint64_t t0 = os_gettime_ns();
				struct video_frame frame;
				if (j.sink.send) {
					j.sink.send(j.sink.param, j.data, j.linesize, j.timestamp);
					sent_++;
				} else if (video_output_lock_frame(j.out, &frame, 1, j.timestamp)) {
					cb_stage_ring_copy(frame.data[0], frame.linesize[0], j.data, j.linesize,
							   j.height);
					video_output_unlock_frame(j.out);
					sent_++;
				} else {
					queue_full_++;
				}
				const uint64_t copy_ns = os_gettime_ns() - t0;
				uint64_t prev = copy_ns_max_.load();
				while (copy_ns > prev && !copy_ns_max_.compare_exchange_weak(prev, copy_ns)) {
				}
				lock.lock();
				job_.pending = false;
				job_.done = true;
				done_cv_.notify_all();
				continue;
			}
			if (quit_)
				return;
		}
	}

	void destroy_slots()
	{
		for (auto &s : slot_) {
			if (s.surf)
				gs_stagesurface_destroy(s.surf);
			s.surf = nullptr;
			s.state = SLOT_FREE;
		}
	}

	/* One line per CB_STAGE_RING_LOG_SECONDS: this window's counts and maxima. With a sink
	   copy_us_max is the longest send. */
	void log_window()
	{
		const auto now = std::chrono::steady_clock::now();
		if (last_log_ == std::chrono::steady_clock::time_point()) {
			last_log_ = now;
			return;
		}
		if (now - last_log_ < std::chrono::seconds(CB_STAGE_RING_LOG_SECONDS))
			return;
		last_log_ = now;
		const uint64_t sent = sent_.load(), queue_full = queue_full_.load();
		obs_log(LOG_INFO,
			"ndi-stage-ring '%s': staged=%llu sent=%llu skipped_busy=%llu queue_full=%llu "
			"map_fail=%llu map_us_max=%llu copy_us_max=%llu (obs#122)",
			name_.c_str(), (unsigned long long)(staged_ - log_prev_.staged),
			(unsigned long long)(sent - log_prev_.sent),
			(unsigned long long)(skipped_busy_ - log_prev_.skipped_busy),
			(unsigned long long)(queue_full - log_prev_.queue_full),
			(unsigned long long)(map_fail_ - log_prev_.map_fail),
			(unsigned long long)(map_ns_max_ / 1000), (unsigned long long)(copy_ns_max_.exchange(0) / 1000));
		log_prev_ = {staged_, sent, skipped_busy_, queue_full, map_fail_};
		map_ns_max_ = 0;
	}

	std::string name_;
	slot slot_[CB_STAGE_RING_SLOTS];
	uint32_t width_ = 0, height_ = 0;
	enum gs_color_format format_ = GS_UNKNOWN;
	bool slots_ok_ = false;
#ifdef _WIN32
	bool loss_registered_ = false;
#endif
	uint64_t tick_ = 0;

	/* graphics-thread counters */
	uint64_t staged_ = 0, skipped_busy_ = 0, map_fail_ = 0, map_ns_max_ = 0;
	/* worker counters */
	std::atomic<uint64_t> sent_{0}, queue_full_{0}, copy_ns_max_{0};
	struct {
		uint64_t staged, sent, skipped_busy, queue_full, map_fail;
	} log_prev_ = {0, 0, 0, 0, 0};
	std::chrono::steady_clock::time_point last_log_{};

	std::mutex mutex_;
	std::condition_variable work_cv_, done_cv_;
	job job_;
	bool quit_ = false;
	std::thread worker_;
};
