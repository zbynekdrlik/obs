/* obs#163: what one 1080p input's first draw costs OBS's graphics thread, call by call.
 *
 * On strih-snv the first use of a 1080p input in a tick takes ~3.5 ms of CPU, far more than a 4 MB
 * copy should. libobs-opengl uploads each plane like this (gl-texture2d.c): bind the texture's pixel
 * buffer, map it with GL_MAP_INVALIDATE_BUFFER_BIT, unbind, copy, bind, unmap, glTexImage2D from the
 * buffer, unbind, with a glGetError after each call. This program does the same calls at 30 ticks a
 * second for four I422 inputs, draws each into a BGRA target as libobs's conversion does, reads two
 * targets back through a ring of three pixel buffers as the NDI senders do, and times each call.
 * Then it does it again with the upload changed in one way at a time.
 *
 * Around it run what a strih box runs: a decoder thread that writes the next frame of each input
 * spread over the tick, a thread that copies the two senders' 8 MB frames out each tick, and in the
 * loaded pass busy codec threads.
 *
 * obs#171: ways 7 and 8 are libobs's new path. The decoder thread writes each frame straight into a
 * slot of a persistently mapped pixel buffer (as cache_video's copy_frame_data does), and the timed
 * thread only polls the slots' fences and runs glTexSubImage2D from the slot plus a fence: no copy.
 * A slot is written again only after its fence signalled (the timed thread polls, the decoder never
 * calls GL). Way 7 keeps the slots in client memory (GL_CLIENT_STORAGE_BIT, what libobs uses), way 8
 * lets the driver choose. Their run also reads one frame back from a slot with the CPU, as an async
 * filter would, against the same read from malloc memory.
 *
 * It needs no display, no root and no headers: a GPU, libEGL and a C compiler.
 *
 *   cc -O2 -o gl-upload-bench gl_upload_bench.c -lpthread -ldl && ./gl-upload-bench
 *
 * About two minutes. Options: -t <seconds per run> -j <busy threads in the loaded pass, 0 = no
 * loaded pass> -d <EGL device> -w <ways>: only these, by number (0 = libobs's own ... 6 = no pixel
 * buffer, 7 and 8 = the decoder writes a persistent slot), e.g. -w 078
 *
 * The phases, ONE INPUT, `stage` and the whole tick are the graphics thread's, in ms. The phases and
 * ONE INPUT are per input and tick (p50/p95 over every input's samples); `stage` and the whole tick
 * are per tick. `decoder` is the decoder thread's write of one input's frame (into malloc memory, or
 * into the slot for ways 7 and 8). */
#define _GNU_SOURCE
#include <dlfcn.h>
#include <emmintrin.h>
#include <pthread.h>
#include <sched.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>
#include <unistd.h>

enum { W = 1920, H = 1080, INPUTS = 4, SENDERS = 2, RING = 3, FRAMES = 6, PLANES = 3, MAX_TICKS = 4000 };
enum { SAMPLES = MAX_TICKS * INPUTS };
#define TICK_NS 33333333LL

/* ---- the GL and EGL this needs, by hand ---- */
typedef void *P;
#define F(ret, name, ...) static ret (*name)(__VA_ARGS__)
F(P, eglGetProcAddress_, const char *);
F(unsigned, eglQueryDevicesEXT, int, P *, int *);
F(P, eglGetPlatformDisplayEXT, unsigned, P, const int *);
F(unsigned, eglInitialize, P, int *, int *);
F(unsigned, eglBindAPI, unsigned);
F(unsigned, eglChooseConfig, P, const int *, P *, int, int *);
F(P, eglCreateContext, P, P, P, const int *);
F(unsigned, eglMakeCurrent, P, P, P, P);
F(const char *, glGetString, unsigned);
F(unsigned, glGetError, void);
F(void, glGenTextures, int, unsigned *);
F(void, glBindTexture, unsigned, unsigned);
F(void, glActiveTexture, unsigned);
F(void, glTexParameteri, unsigned, unsigned, int);
F(void, glTexImage2D, unsigned, int, int, int, int, int, unsigned, unsigned, const void *);
F(void, glTexSubImage2D, unsigned, int, int, int, int, int, unsigned, unsigned, const void *);
F(void, glGetTexImage, unsigned, int, unsigned, unsigned, void *);
F(void, glPixelStorei, unsigned, int);
F(void, glGenBuffers, int, unsigned *);
F(void, glBindBuffer, unsigned, unsigned);
F(void, glBufferData, unsigned, long, const void *, unsigned);
F(void, glBufferStorage, unsigned, long, const void *, unsigned);
F(void *, glMapBufferRange, unsigned, long, long, unsigned);
F(void *, glMapBuffer, unsigned, unsigned);
F(unsigned char, glUnmapBuffer, unsigned);
F(void, glGenFramebuffers, int, unsigned *);
F(void, glBindFramebuffer, unsigned, unsigned);
F(void, glFramebufferTexture2D, unsigned, unsigned, unsigned, unsigned, int);
F(void, glViewport, int, int, int, int);
F(unsigned, glCreateShader, unsigned);
F(void, glShaderSource, unsigned, int, const char *const *, const int *);
F(void, glCompileShader, unsigned);
F(void, glGetShaderiv, unsigned, unsigned, int *);
F(unsigned, glCreateProgram, void);
F(void, glAttachShader, unsigned, unsigned);
F(void, glLinkProgram, unsigned);
F(void, glGetProgramiv, unsigned, unsigned, int *);
F(void, glUseProgram, unsigned);
F(int, glGetUniformLocation, unsigned, const char *);
F(void, glUniform1i, int, int);
F(void, glGenVertexArrays, int, unsigned *);
F(void, glBindVertexArray, unsigned);
F(void, glDrawArrays, unsigned, int, int);
F(void, glFlush, void);
F(void, glDeleteTextures, int, const unsigned *);
F(void, glDeleteBuffers, int, const unsigned *);
F(void, glDeleteFramebuffers, int, const unsigned *);
F(P, glFenceSync, unsigned, unsigned);
F(unsigned, glClientWaitSync, P, unsigned, uint64_t);
F(void, glDeleteSync, P);
F(void, glGetIntegerv, unsigned, int *);
F(const char *, glGetStringi, unsigned, unsigned);

#define TEX2D 0x0DE1
#define R8 0x8229
#define RED 0x1903
#define RGBA8 0x8058
#define BGRA 0x80E1
#define UBYTE 0x1401
#define UNPACK 0x88EC
#define PACK 0x88EB

static void die(const char *what)
{
	fprintf(stderr, "gl-upload-bench: %s\n", what);
	exit(1);
}

static P load(const char *name)
{
	P p = eglGetProcAddress_(name);
	if (!p) {
		fprintf(stderr, "gl-upload-bench: no %s\n", name);
		exit(1);
	}
	return p;
}

static int64_t clock_ns(clockid_t id)
{
	struct timespec t;
	clock_gettime(id, &t);
	return t.tv_sec * 1000000000LL + t.tv_nsec;
}

/* ---- the input frames, written by another thread as a decoder does ---- */
static size_t plane_size(int p)
{
	return (size_t)(p ? W / 2 : W) * H;
}
static uint8_t *frame[INPUTS][FRAMES][PLANES];
static int now_tick, staged_tick = -1, stopping;

static int get(const int *v)
{
	return __atomic_load_n(v, __ATOMIC_ACQUIRE);
}
static void put(int *v, int value)
{
	__atomic_store_n(v, value, __ATOMIC_RELEASE);
}

/* obs#171: the persistent slots of ways 7 and 8, FRAMES per input, each one I422 frame with its
 * planes packed as libobs's slot does (each plane at a 64-byte boundary). Frame n of an input lives
 * in slot n % FRAMES. The decoder writes a FREE slot and makes it FULL; the timed thread uploads a
 * FULL slot and fences it (FENCED); its poll makes a FENCED slot FREE once the fence signalled. */
enum slot_state { SLOT_FREE, SLOT_FULL, SLOT_FENCED };
static int slotted_run;
static unsigned slot_buf[INPUTS][FRAMES];
static uint8_t *slot_mem[INPUTS][FRAMES];
static int slot_state[INPUTS][FRAMES];
static size_t slot_offset[PLANES];
static long slot_size;

/* the decoder's write of one input's frame, and how often it waited for a slot */
static double dec_wall[SAMPLES], dec_cpu[SAMPLES];
static int dec_n, dec_waits;

/* Each tick's frames ahead of the graphics thread, one input after another spread over the tick,
 * as four decoders deliver them. */
static void *decoder(void *arg)
{
	int done = 1;
	(void)arg;
	while (!get(&stopping)) {
		if (done > get(&now_tick) + 2) {
			usleep(500);
			continue;
		}
		for (int i = 0; i < INPUTS && !get(&stopping); i++) {
			uint8_t *dst[PLANES];
			const int s = done % FRAMES;
			if (slotted_run) {
				/* the slot's last upload must be off the GPU: the timed thread's poll says so */
				while (get(&slot_state[i][s]) != SLOT_FREE && !get(&stopping)) {
					dec_waits++;
					usleep(200);
				}
				for (int p = 0; p < PLANES; p++)
					dst[p] = slot_mem[i][s] + slot_offset[p];
			} else {
				for (int p = 0; p < PLANES; p++)
					dst[p] = frame[i][s][p];
			}
			const int64_t w0 = clock_ns(CLOCK_MONOTONIC), c0 = clock_ns(CLOCK_THREAD_CPUTIME_ID);
			for (int p = 0; p < PLANES; p++)
				memset(dst[p], (done * 7 + i * 31 + p) & 255, plane_size(p));
			if (dec_n < SAMPLES) {
				dec_wall[dec_n] = (double)(clock_ns(CLOCK_MONOTONIC) - w0) / 1e6;
				dec_cpu[dec_n] = (double)(clock_ns(CLOCK_THREAD_CPUTIME_ID) - c0) / 1e6;
				dec_n++;
			}
			if (slotted_run)
				put(&slot_state[i][s], SLOT_FULL);
			usleep((useconds_t)(TICK_NS / 1000 / (2 * INPUTS)));
		}
		done++;
	}
	return NULL;
}

/* The senders' worker: once a tick's targets are staged, copies each sender's read-back frame (8 MB)
 * out, as the NDI senders' ring worker does after the aux pass. It reads a ring of RING frames per
 * sender (48 MB, more than a last-level cache), so the source arrives cold like a GPU-written one. */
static void *sender_copy(void *arg)
{
	const size_t n = (size_t)W * H * 4;
	uint8_t *from[SENDERS][RING], *to = malloc(n);
	int seen = -1;
	(void)arg;
	if (!to)
		die("out of memory");
	for (int s = 0; s < SENDERS; s++)
		for (int r = 0; r < RING; r++) {
			from[s][r] = malloc(n);
			if (!from[s][r])
				die("out of memory");
			memset(from[s][r], 3 + s + r, n);
		}
	while (!get(&stopping)) {
		const int tick = get(&staged_tick);
		if (tick == seen || tick < 0) {
			usleep(500);
			continue;
		}
		seen = tick;
		for (int s = 0; s < SENDERS; s++) {
			memcpy(to, from[s][tick % RING], n);
			__asm__ volatile("" : : "r"(to) : "memory"); /* the copy is not a dead store */
		}
	}
	for (int s = 0; s < SENDERS; s++)
		for (int r = 0; r < RING; r++)
			free(from[s][r]);
	free(to);
	return NULL;
}

/* A busy codec thread: arithmetic over a buffer that does not fit its cache. */
static void *busy(void *arg)
{
	const size_t n = 8u << 20;
	uint8_t *a = malloc(n), *b = malloc(n);
	(void)arg;
	if (!a || !b)
		die("out of memory");
	memset(a, 1, n);
	memset(b, 2, n);
	while (!get(&stopping)) {
		for (size_t i = 0; i < n; i++)
			b[i] = (uint8_t)((a[i] * 5 + b[i] * 3 + 7) >> 2);
		uint8_t *t = a;
		a = b;
		b = t;
	}
	free(a);
	free(b);
	return NULL;
}

/* ---- the upload, in each way ---- */
enum way { NOW, SUBIMAGE, STREAM, PERSISTENT, PERSISTENT_CLIENT, NT_COPY, NO_PBO, SLOT, SLOT_DEVICE, WAYS };
static const char *way_name[WAYS] = {
	"now: map-invalidate + glTexImage2D (libobs)",
	"glTexSubImage2D instead",
	"GL_STREAM_DRAW buffer + SubImage",
	"persistent mapped ring + SubImage, a fence per slot",
	"persistent ring in client memory + SubImage, a fence per slot",
	"now, with a non-temporal (streaming) copy",
	"no pixel buffer: glTexSubImage2D from the frame",
	"obs#171: the decoder writes a persistent slot (client memory); SubImage from it + a fence",
	"obs#171: the decoder writes a persistent slot (driver's memory); SubImage from it + a fence",
};
static int persistent(enum way way)
{
	return way == PERSISTENT || way == PERSISTENT_CLIENT;
}
/* obs#171: the frame already sits in a slot the decoder wrote */
static int slotted(enum way way)
{
	return way == SLOT || way == SLOT_DEVICE;
}
/* per input and tick; WAIT is the fence wait before a persistent slot is written again */
enum phase { WAIT, MAP, COPY, UNMAP, TEXIMAGE, DRAW, PHASES };
static const char *phase_name[PHASES] = {"wait", "map", "copy", "unmap", "teximage", "draw"};

static unsigned tex[INPUTS][PLANES], pbo[INPUTS][PLANES][RING], target_tex[INPUTS], target_fbo[INPUTS];
static uint8_t *mapped[INPUTS][PLANES][RING];
static P fence[INPUTS][PLANES][RING];
static P slot_fence[INPUTS][FRAMES]; /* obs#171: the last upload from each slot */
static int slot_late;                 /* obs#171: ticks whose slot the decoder had not filled yet */
static unsigned stage_pbo[SENDERS][RING], program;
static int has_buffer_storage;
/* [PHASES] = the input's whole upload and draw; ticks: [0] stage, [1] the whole tick */
static double in_wall[PHASES + 1][SAMPLES], in_cpu[PHASES + 1][SAMPLES];
static double tick_wall[2][MAX_TICKS], tick_cpu[2][MAX_TICKS];

/* libobs's gl_success(): a glGetError after each call */
static void ok(const char *what)
{
	unsigned e = glGetError();
	if (e) {
		fprintf(stderr, "gl-upload-bench: %s: GL error 0x%x\n", what, e);
		exit(1);
	}
}

static unsigned shader(unsigned type, const char *src)
{
	int good = 0;
	unsigned s = glCreateShader(type);
	glShaderSource(s, 1, &src, NULL);
	glCompileShader(s);
	glGetShaderiv(s, 0x8B81, &good);
	if (!good)
		die("the shader does not compile");
	return s;
}

static void make_program(void)
{
	int good = 0;
	unsigned vao;
	program = glCreateProgram();
	glAttachShader(program, shader(0x8B31, "#version 330 core\nout vec2 uv;\nvoid main(){vec2 p=vec2((gl_VertexID<<1)&2,"
					       "gl_VertexID&2);uv=p;gl_Position=vec4(p*2.0-1.0,0.0,1.0);}\n"));
	glAttachShader(program, shader(0x8B30, "#version 330 core\nin vec2 uv;\nout vec4 c;\nuniform sampler2D y,u,v;\nvoid main(){"
					       "float Y=1.164*(texture(y,uv).r-0.0627),U=texture(u,uv).r-0.5,V=texture(v,uv).r-0.5;"
					       "c=vec4(Y+1.793*V,Y-0.213*U-0.533*V,Y+2.112*U,1.0);}\n"));
	glLinkProgram(program);
	glGetProgramiv(program, 0x8B82, &good);
	if (!good)
		die("the program does not link");
	glUseProgram(program);
	glUniform1i(glGetUniformLocation(program, "y"), 0);
	glUniform1i(glGetUniformLocation(program, "u"), 1);
	glUniform1i(glGetUniformLocation(program, "v"), 2);
	glGenVertexArrays(1, &vao);
	glBindVertexArray(vao);
}

static void set_filter(void)
{
	glTexParameteri(TEX2D, 0x2801, 0x2601);
	glTexParameteri(TEX2D, 0x2800, 0x2601);
	glTexParameteri(TEX2D, 0x2802, 0x812F);
	glTexParameteri(TEX2D, 0x2803, 0x812F);
	glTexParameteri(TEX2D, 0x813D, 0);
}

/* fresh objects for each run, so one way never inherits another's buffers */
static void make_objects(enum way way)
{
	const int ring = persistent(way) ? RING : 1;
	glPixelStorei(0x0CF5, 1);
	for (int i = 0; i < INPUTS; i++) {
		glGenTextures(PLANES, tex[i]);
		for (int p = 0; p < PLANES; p++) {
			glBindTexture(TEX2D, tex[i][p]);
			glTexImage2D(TEX2D, 0, R8, p ? W / 2 : W, H, 0, RED, UBYTE, NULL);
			set_filter();
			glGenBuffers(ring, pbo[i][p]);
			for (int r = 0; r < ring; r++) {
				const long size = (long)plane_size(p);
				fence[i][p][r] = NULL;
				glBindBuffer(UNPACK, pbo[i][p][r]);
				if (persistent(way)) {
					const unsigned bits = 0x0002 | 0x0040 | 0x0080; /* write, persistent, coherent */
					glBufferStorage(UNPACK, size, NULL, bits | (way == PERSISTENT_CLIENT ? 0x0200 : 0));
					mapped[i][p][r] = glMapBufferRange(UNPACK, 0, size, bits);
					if (!mapped[i][p][r])
						die("no persistent mapping");
				} else {
					glBufferData(UNPACK, size, NULL, way == STREAM ? 0x88E0 : 0x88E8);
				}
			}
			glBindBuffer(UNPACK, 0);
		}
		glGenTextures(1, &target_tex[i]);
		glBindTexture(TEX2D, target_tex[i]);
		glTexImage2D(TEX2D, 0, RGBA8, W, H, 0, BGRA, UBYTE, NULL);
		set_filter();
		glGenFramebuffers(1, &target_fbo[i]);
		glBindFramebuffer(0x8D40, target_fbo[i]);
		glFramebufferTexture2D(0x8D40, 0x8CE0, TEX2D, target_tex[i], 0);
	}
	for (int s = 0; s < SENDERS; s++) {
		glGenBuffers(RING, stage_pbo[s]);
		for (int r = 0; r < RING; r++) {
			glBindBuffer(PACK, stage_pbo[s][r]);
			glBufferData(PACK, (long)W * H * 4, NULL, 0x88E9);
		}
		glBindBuffer(PACK, 0);
	}
	if (slotted(way)) {
		/* obs#171: libobs's slot: read + write, persistent, coherent; way 7 in client memory */
		const unsigned bits = 0x0001 | 0x0002 | 0x0040 | 0x0080;
		for (int i = 0; i < INPUTS; i++)
			for (int s = 0; s < FRAMES; s++) {
				glGenBuffers(1, &slot_buf[i][s]);
				glBindBuffer(UNPACK, slot_buf[i][s]);
				glBufferStorage(UNPACK, slot_size, NULL, bits | (way == SLOT ? 0x0200 : 0));
				slot_mem[i][s] = glMapBufferRange(UNPACK, 0, slot_size, bits);
				if (!slot_mem[i][s])
					die("no persistent slot mapping");
				slot_fence[i][s] = NULL;
				put(&slot_state[i][s], SLOT_FREE);
			}
		glBindBuffer(UNPACK, 0);
	}
	ok("make the objects");
}

static void drop_objects(enum way way)
{
	for (int i = 0; i < INPUTS; i++) {
		glDeleteTextures(PLANES, tex[i]);
		for (int p = 0; p < PLANES; p++) {
			for (int r = 0; r < RING; r++)
				if (fence[i][p][r]) {
					glDeleteSync(fence[i][p][r]);
					fence[i][p][r] = NULL;
				}
			glDeleteBuffers(persistent(way) ? RING : 1, pbo[i][p]);
		}
		glDeleteFramebuffers(1, &target_fbo[i]);
		glDeleteTextures(1, &target_tex[i]);
	}
	for (int s = 0; s < SENDERS; s++)
		glDeleteBuffers(RING, stage_pbo[s]);
	if (slotted(way))
		for (int i = 0; i < INPUTS; i++)
			for (int s = 0; s < FRAMES; s++) {
				if (slot_fence[i][s]) {
					glDeleteSync(slot_fence[i][s]);
					slot_fence[i][s] = NULL;
				}
				glDeleteBuffers(1, &slot_buf[i][s]); /* unmaps it */
				slot_mem[i][s] = NULL;
			}
	ok("drop the objects");
}

struct span {
	int64_t wall, cpu;
};
static struct span span_now(void)
{
	return (struct span){clock_ns(CLOCK_MONOTONIC), clock_ns(CLOCK_THREAD_CPUTIME_ID)};
}
static void add(double *wall, double *cpu, struct span *from)
{
	const struct span to = span_now();
	*wall += (double)(to.wall - from->wall) / 1e6;
	*cpu += (double)(to.cpu - from->cpu) / 1e6;
	*from = to;
}
#define ADD(phase, k, t) add(&in_wall[phase][k], &in_cpu[phase][k], t)

/* the copy with streaming stores: no read-for-ownership of the destination, no cache pollution */
static void stream_copy(uint8_t *dst, const uint8_t *src, size_t size)
{
	size_t i = 0;
	for (; i + 64 <= size; i += 64) {
		const __m128i a = _mm_loadu_si128((const __m128i *)(src + i)), b = _mm_loadu_si128((const __m128i *)(src + i + 16)),
			      c = _mm_loadu_si128((const __m128i *)(src + i + 32)), d = _mm_loadu_si128((const __m128i *)(src + i + 48));
		_mm_stream_si128((__m128i *)(dst + i), a);
		_mm_stream_si128((__m128i *)(dst + i + 16), b);
		_mm_stream_si128((__m128i *)(dst + i + 32), c);
		_mm_stream_si128((__m128i *)(dst + i + 48), d);
	}
	memcpy(dst + i, src + i, size - i);
	_mm_sfence();
}

/* obs#171: libobs's new path for one input. The poll (async_slots_poll) frees every slot whose
 * upload the GPU finished; then gs_texture_set_image_from_buffer per plane: bind the slot, the row
 * length, glTexSubImage2D at the plane's offset, a new fence for the slot. No copy on this thread. */
static void upload_slot(int input, int tick)
{
	const int k = tick * INPUTS + input, s = tick % FRAMES;
	struct span t = span_now();
	for (int f = 0; f < FRAMES; f++) {
		if (get(&slot_state[input][f]) != SLOT_FENCED)
			continue;
		const unsigned r = glClientWaitSync(slot_fence[input][f], 0, 0); /* no wait, no flush */
		if (r == 0x911D)                                                  /* WAIT_FAILED */
			die("a slot's fence failed");
		if (r == 0x911B) /* TIMEOUT_EXPIRED: still on the GPU */
			continue;
		glDeleteSync(slot_fence[input][f]);
		slot_fence[input][f] = NULL;
		put(&slot_state[input][f], SLOT_FREE);
	}
	ADD(WAIT, k, &t);
	if (get(&slot_state[input][s]) != SLOT_FULL) {
		slot_late++; /* libobs would keep the last picture */
		return;
	}
	for (int p = 0; p < PLANES; p++) {
		const int w = p ? W / 2 : W;
		glBindBuffer(UNPACK, slot_buf[input][s]);
		ok("bind the slot");
		glPixelStorei(0x0CF2, w); /* GL_UNPACK_ROW_LENGTH = the plane's linesize */
		glPixelStorei(0x0CF5, 1);
		glBindTexture(TEX2D, tex[input][p]);
		ok("bind the texture");
		glTexSubImage2D(TEX2D, 0, 0, 0, w, H, RED, UBYTE, (const void *)(uintptr_t)slot_offset[p]);
		ok("glTexSubImage2D from the slot");
		glBindTexture(TEX2D, 0);
		ok("unbind the texture");
		glPixelStorei(0x0CF2, 0);
		glPixelStorei(0x0CF5, 1); /* the bench's own alignment (libobs restores GL's default, 4) */
		glBindBuffer(UNPACK, 0);
		ok("unbind the slot");
		if (slot_fence[input][s])
			glDeleteSync(slot_fence[input][s]);
		slot_fence[input][s] = glFenceSync(0x9117, 0);
		ok("glFenceSync");
	}
	ADD(TEXIMAGE, k, &t);
	put(&slot_state[input][s], SLOT_FENCED);
}

/* obs#171: a CPU read of one whole frame (all planes) out of a slot, as an async filter reading a
 * cached frame does, against the same read out of malloc memory. Each source is read once, after
 * 96 MB of writes, so neither sits in a cache; the least of FRAMES reads. */
static double read_from_slot, read_from_heap;
static void read_back(void)
{
	uint8_t *to = malloc((size_t)slot_size);
	double from_slot = 1e9, from_heap = 1e9;
	if (!to)
		die("out of memory");
	for (int i = 0; i < INPUTS; i++)
		for (int s = 0; s < FRAMES; s++)
			memset(slot_mem[i][s], 16 + s, (size_t)slot_size);
	for (int s = 0; s < FRAMES; s++) {
		int64_t t0 = clock_ns(CLOCK_MONOTONIC);
		memcpy(to, slot_mem[0][s], (size_t)slot_size);
		__asm__ volatile("" : : "r"(to) : "memory");
		const double a = (double)(clock_ns(CLOCK_MONOTONIC) - t0) / 1e6;
		t0 = clock_ns(CLOCK_MONOTONIC);
		for (int p = 0; p < PLANES; p++)
			memcpy(to + slot_offset[p], frame[0][s][p], plane_size(p));
		__asm__ volatile("" : : "r"(to) : "memory");
		const double b = (double)(clock_ns(CLOCK_MONOTONIC) - t0) / 1e6;
		from_slot = a < from_slot ? a : from_slot;
		from_heap = b < from_heap ? b : from_heap;
	}
	read_from_slot = from_slot;
	read_from_heap = from_heap;
	free(to);
}

static void upload(enum way way, int input, int tick)
{
	const int k = tick * INPUTS + input;
	if (slotted(way)) {
		upload_slot(input, tick);
		return;
	}
	for (int p = 0; p < PLANES; p++) {
		const uint8_t *data = frame[input][tick % FRAMES][p];
		const size_t size = plane_size(p);
		const int w = p ? W / 2 : W, slot = persistent(way) ? tick % RING : 0;
		struct span t = span_now();
		if (way == NO_PBO) {
			glBindTexture(TEX2D, tex[input][p]);
			ok("bind the texture");
			glTexSubImage2D(TEX2D, 0, 0, 0, w, H, RED, UBYTE, data);
			ok("glTexSubImage2D");
			glBindTexture(TEX2D, 0);
			ok("unbind the texture");
			ADD(TEXIMAGE, k, &t);
			continue;
		}
		uint8_t *dst = mapped[input][p][slot];
		if (persistent(way)) {
			/* the GPU may still read this slot from RING ticks ago */
			if (fence[input][p][slot]) {
				const unsigned r = glClientWaitSync(fence[input][p][slot], 0x1, 1000000000ull);
				if (r != 0x911A && r != 0x911C) /* ALREADY_SIGNALED, CONDITION_SATISFIED */
					die("a slot's fence did not signal within 1 s");
				glDeleteSync(fence[input][p][slot]);
				fence[input][p][slot] = NULL;
			}
			ADD(WAIT, k, &t);
		} else {
			glBindBuffer(UNPACK, pbo[input][p][0]);
			ok("bind the pixel buffer");
			dst = glMapBufferRange(UNPACK, 0, (long)size, 0x0002 | 0x0008); /* write, invalidate buffer */
			ok("glMapBufferRange");
			if (!dst)
				die("no mapping");
			glBindBuffer(UNPACK, 0);
			ok("unbind the pixel buffer");
			ADD(MAP, k, &t);
		}
		if (way == NT_COPY)
			stream_copy(dst, data, size);
		else
			memcpy(dst, data, size);
		ADD(COPY, k, &t);
		glBindBuffer(UNPACK, pbo[input][p][slot]);
		ok("bind the pixel buffer");
		if (!persistent(way)) {
			glUnmapBuffer(UNPACK);
			ok("glUnmapBuffer");
		}
		ADD(UNMAP, k, &t);
		glBindTexture(TEX2D, tex[input][p]);
		ok("bind the texture");
		if (way == NOW || way == NT_COPY)
			glTexImage2D(TEX2D, 0, R8, w, H, 0, RED, UBYTE, NULL);
		else
			glTexSubImage2D(TEX2D, 0, 0, 0, w, H, RED, UBYTE, NULL);
		ok("the texture from the pixel buffer");
		if (persistent(way)) {
			fence[input][p][slot] = glFenceSync(0x9117, 0); /* GPU commands complete */
			ok("glFenceSync");
		}
		glBindBuffer(UNPACK, 0);
		ok("unbind the pixel buffer");
		glBindTexture(TEX2D, 0);
		ok("unbind the texture");
		ADD(TEXIMAGE, k, &t);
	}
}

static int by_value(const void *a, const void *b)
{
	const double x = *(const double *)a, y = *(const double *)b;
	return (x > y) - (x < y);
}
static double pct(const double *v, int n, double q)
{
	static double s[SAMPLES];
	memcpy(s, v, (size_t)n * sizeof *v);
	qsort(s, (size_t)n, sizeof *s, by_value);
	return s[(int)((n - 1) * q)];
}

static void run(enum way way, int ticks, int busy_threads)
{
	const int samples = ticks * INPUTS;
	pthread_t dec, copier, load_thread[64];
	memset(in_wall, 0, sizeof in_wall);
	memset(in_cpu, 0, sizeof in_cpu);
	memset(tick_wall, 0, sizeof tick_wall);
	memset(tick_cpu, 0, sizeof tick_cpu);
	put(&now_tick, 0);
	put(&staged_tick, -1);
	put(&stopping, 0);
	make_objects(way);
	dec_n = dec_waits = slot_late = 0;
	slotted_run = slotted(way);
	if (slotted_run)
		read_back();
	pthread_create(&dec, NULL, decoder, NULL);
	pthread_create(&copier, NULL, sender_copy, NULL);
	for (int i = 0; i < busy_threads; i++)
		pthread_create(&load_thread[i], NULL, busy, NULL);
	usleep(200000);

	int64_t due = clock_ns(CLOCK_MONOTONIC);
	for (int tick = 0; tick < ticks; tick++) {
		const struct span tick_start = span_now();
		put(&now_tick, tick);
		for (int i = 0; i < INPUTS; i++) {
			const int k = tick * INPUTS + i;
			upload(way, i, tick);
			struct span t = span_now();
			glBindFramebuffer(0x8D40, target_fbo[i]);
			glViewport(0, 0, W, H);
			for (int p = 0; p < PLANES; p++) {
				glActiveTexture(0x84C0 + (unsigned)p);
				glBindTexture(TEX2D, tex[i][p]);
			}
			glDrawArrays(4, 0, 3);
			glActiveTexture(0x84C0);
			ADD(DRAW, k, &t);
		}
		struct span t = span_now();
		for (int s = 0; s < SENDERS; s++) {
			/* map the slot staged RING - 1 ticks ago, then stage this tick's target */
			glBindBuffer(PACK, stage_pbo[s][(tick + 1) % RING]);
			if (tick >= RING - 1) {
				if (!glMapBuffer(PACK, 0x88B8))
					die("no stage mapping");
				glUnmapBuffer(PACK);
			}
			glBindBuffer(PACK, stage_pbo[s][tick % RING]);
			glBindTexture(TEX2D, target_tex[s]);
			glGetTexImage(TEX2D, 0, BGRA, UBYTE, NULL);
			glBindTexture(TEX2D, 0);
			glBindBuffer(PACK, 0);
		}
		glFlush();
		add(&tick_wall[0][tick], &tick_cpu[0][tick], &t);
		put(&staged_tick, tick);
		struct span whole = tick_start;
		add(&tick_wall[1][tick], &tick_cpu[1][tick], &whole);
		due += TICK_NS;
		const struct timespec until = {due / 1000000000LL, due % 1000000000LL};
		clock_nanosleep(CLOCK_MONOTONIC, TIMER_ABSTIME, &until, NULL);
	}
	ok("the run");
	put(&stopping, 1);
	pthread_join(dec, NULL);
	pthread_join(copier, NULL);
	for (int i = 0; i < busy_threads; i++)
		pthread_join(load_thread[i], NULL);
	drop_objects(way);

	for (int k = 0; k < samples; k++)
		for (int p = 0; p < PHASES; p++) {
			in_wall[PHASES][k] += in_wall[p][k];
			in_cpu[PHASES][k] += in_cpu[p][k];
		}
	printf("%s, %d busy threads\n ", way_name[way], busy_threads);
	for (int p = 0; p < PHASES; p++)
		printf(" %s %.2f/%.2f (cpu %.2f)", phase_name[p], pct(in_wall[p], samples, .5), pct(in_wall[p], samples, .95),
		       pct(in_cpu[p], samples, .5));
	printf("\n  ONE INPUT p50 %.2f ms p95 %.2f ms cpu %.2f ms | stage p50 %.2f p95 %.2f | the whole tick p50 %.2f ms p95 %.2f ms\n",
	       pct(in_wall[PHASES], samples, .5), pct(in_wall[PHASES], samples, .95), pct(in_cpu[PHASES], samples, .5),
	       pct(tick_wall[0], ticks, .5), pct(tick_wall[0], ticks, .95), pct(tick_wall[1], ticks, .5),
	       pct(tick_wall[1], ticks, .95));
	/* obs#171: the other thread's share: the decoder's write of one input's frame */
	printf("  decoder per input frame p50 %.2f ms p95 %.2f ms cpu p50 %.2f ms p95 %.2f ms", pct(dec_wall, dec_n, .5),
	       pct(dec_wall, dec_n, .95), pct(dec_cpu, dec_n, .5), pct(dec_cpu, dec_n, .95));
	if (slotted(way))
		printf(" | waited for a free slot %d times, %d uploads found no frame yet | a CPU read of one frame: from a slot %.2f ms, from malloc %.2f ms",
		       dec_waits, slot_late, read_from_slot, read_from_heap);
	printf("\n");
	fflush(stdout);
}

static P try_context(P dpy, P config, int major, int minor)
{
	const int attr[] = {0x3098, major, 0x30FB, minor, 0x30FD, 1, 0x3038}; /* core profile */
	return eglCreateContext(dpy, config, NULL, attr);
}

static void open_gl(int wanted)
{
	P egl = dlopen("libEGL.so.1", RTLD_NOW | RTLD_GLOBAL), devices[16], dpy = NULL, config = NULL, ctx;
	int n = 0, configs = 0;
	const int config_attr[] = {0x3040, 0x0008, 0x3033, 0x0001, 0x3038}; /* OpenGL, pbuffer */
	if (!egl)
		die("no libEGL.so.1");
	*(P *)&eglGetProcAddress_ = dlsym(egl, "eglGetProcAddress");
	if (!eglGetProcAddress_)
		die("no eglGetProcAddress");
#define L(name) *(P *)&name = load(#name)
	L(eglQueryDevicesEXT), L(eglGetPlatformDisplayEXT), L(eglInitialize), L(eglBindAPI), L(eglChooseConfig);
	L(eglCreateContext), L(eglMakeCurrent), L(glGetString);
	if (!eglQueryDevicesEXT(16, devices, &n) || !n)
		die("no EGL device");
	for (int d = wanted < 0 ? 0 : wanted; d < n; d++) {
		dpy = eglGetPlatformDisplayEXT(0x313F, devices[d], NULL);
		if (dpy && eglInitialize(dpy, NULL, NULL) && eglBindAPI(0x30A2) &&
		    eglChooseConfig(dpy, config_attr, &config, 1, &configs) && configs &&
		    ((ctx = try_context(dpy, config, 4, 4)) || (ctx = try_context(dpy, config, 3, 3))) &&
		    eglMakeCurrent(dpy, NULL, NULL, ctx)) {
			const char *vendor = glGetString(0x1F00);
			printf("EGL device %d of %d: %s | %s | %s\n", d, n, vendor, glGetString(0x1F01), glGetString(0x1F02));
			if (wanted >= 0 || strstr(vendor, "NVIDIA"))
				goto found;
			eglMakeCurrent(dpy, NULL, NULL, NULL);
		}
		if (wanted >= 0)
			break;
	}
	die("no NVIDIA EGL device (-d <n> takes another one)");
found:
	L(glGetError), L(glGenTextures), L(glBindTexture), L(glActiveTexture), L(glTexParameteri), L(glTexImage2D);
	L(glTexSubImage2D), L(glGetTexImage), L(glPixelStorei), L(glGenBuffers), L(glBindBuffer), L(glBufferData);
	L(glMapBufferRange), L(glMapBuffer), L(glUnmapBuffer), L(glGenFramebuffers);
	L(glBindFramebuffer), L(glFramebufferTexture2D), L(glViewport), L(glCreateShader), L(glShaderSource);
	L(glCompileShader), L(glGetShaderiv), L(glCreateProgram), L(glAttachShader), L(glLinkProgram);
	L(glGetProgramiv), L(glUseProgram), L(glGetUniformLocation), L(glUniform1i), L(glGenVertexArrays);
	L(glBindVertexArray), L(glDrawArrays), L(glFlush), L(glDeleteTextures), L(glDeleteBuffers), L(glDeleteFramebuffers);
	L(glFenceSync), L(glClientWaitSync), L(glDeleteSync), L(glGetIntegerv), L(glGetStringi);
	/* the persistent ways need GL 4.4 or ARB_buffer_storage, and the entry point */
	*(P *)&glBufferStorage = eglGetProcAddress_("glBufferStorage");
	int major = 0, minor = 0, extensions = 0;
	glGetIntegerv(0x821B, &major);
	glGetIntegerv(0x821C, &minor);
	has_buffer_storage = major > 4 || (major == 4 && minor >= 4);
	glGetIntegerv(0x821D, &extensions);
	for (int i = 0; i < extensions && !has_buffer_storage; i++)
		has_buffer_storage = !strcmp(glGetStringi(0x1F03, (unsigned)i), "GL_ARB_buffer_storage");
	has_buffer_storage = has_buffer_storage && glBufferStorage;
	ok("the context");
}

int main(int argc, char **argv)
{
	int seconds = 4, busy_threads = 10, device = -1, c;
	const char *ways = NULL;
	while ((c = getopt(argc, argv, "t:j:d:w:")) != -1) {
		if (c == 't')
			seconds = atoi(optarg);
		else if (c == 'j')
			busy_threads = atoi(optarg);
		else if (c == 'd')
			device = atoi(optarg);
		else if (c == 'w')
			ways = optarg;
		else
			return 2;
	}
	if (seconds < 1 || busy_threads < 0 || busy_threads > 64)
		die("-t from 1, -j 0 to 64");
	const int ticks = seconds * 30 < MAX_TICKS ? seconds * 30 : MAX_TICKS;
	setvbuf(stdout, NULL, _IOLBF, 0);
	cpu_set_t cpus;
	if (sched_getaffinity(0, sizeof cpus, &cpus) == 0) {
		const int n = CPU_COUNT(&cpus);
		printf("%d CPUs allowed\n", n);
		if (n < 3)
			printf("WARNING: the decoder, the senders' copy and any busy threads share these CPUs with the timed thread: wall times include their scheduling, CPU times their cache traffic\n");
	}
	open_gl(device);
	for (int i = 0; i < INPUTS; i++)
		for (int f = 0; f < FRAMES; f++)
			for (int p = 0; p < PLANES; p++) {
				frame[i][f][p] = malloc(plane_size(p));
				if (!frame[i][f][p])
					die("out of memory");
				memset(frame[i][f][p], 128, plane_size(p));
			}
	make_program();
	/* obs#171: a slot holds one I422 frame, each plane at a 64-byte boundary, as in libobs */
	for (int p = 0; p < PLANES; p++) {
		slot_offset[p] = (size_t)slot_size;
		slot_size += (long)((plane_size(p) + 63) & ~(size_t)63);
	}
	printf("ms; %d inputs %dx%d I422, 30 ticks/s, %d ticks (%.1f s) per run\n", INPUTS, W, H, ticks, ticks / 30.0);
	for (int loaded = 0; loaded < (busy_threads ? 2 : 1); loaded++)
		for (int way = 0; way < WAYS; way++) {
			if (ways && !strchr(ways, '0' + way))
				continue;
			if ((persistent((enum way)way) || slotted((enum way)way)) && !has_buffer_storage) {
				printf("%s: skipped, no GL 4.4 and no GL_ARB_buffer_storage\n", way_name[way]);
				continue;
			}
			run((enum way)way, ticks, loaded ? busy_threads : 0);
		}
	return 0;
}
