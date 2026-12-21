/* camera-box#1387 (strih-snv reboot 4.11.2026 20:49): OBS started before the network, the JPEG XS
 * program output's sender could not connect ("Network is unreachable"), the output logged "did not
 * start" and was never tried again -- the stream program stayed black for 30 min. The output's
 * supervisor now retries a wanted, inactive output every 2 s and logs a start error once per outage.
 * This runs those pure decisions (jxs-output-decide.h). */
#include <stdio.h>
#include <string.h>

#include "jxs-output-decide.h"

static int failures;

#define CHECK(cond, what)                                              \
	do {                                                           \
		int ok_ = (cond);                                      \
		printf("%s %s\n", ok_ ? "ok  " : "FAIL", what);        \
		if (!ok_)                                              \
			failures++;                                    \
	} while (0)

#define S 1000000000ULL

int main(void)
{
	struct cb_jxs_out_retry r = {0};

	/* obs#81 (vstack#18): every pace source code has its status word, 5 = frame-spread. */
	CHECK(strcmp(cb_jxs_out_pace_source(0), "line-rate") == 0, "pace source 0 is line-rate");
	CHECK(strcmp(cb_jxs_out_pace_source(1), "fixed") == 0, "pace source 1 is fixed");
	CHECK(strcmp(cb_jxs_out_pace_source(2), "receiver-link") == 0, "pace source 2 is receiver-link");
	CHECK(strcmp(cb_jxs_out_pace_source(3), "start-spread") == 0, "pace source 3 is start-spread");
	CHECK(strcmp(cb_jxs_out_pace_source(4), "congestion") == 0, "pace source 4 is congestion");
	CHECK(strcmp(cb_jxs_out_pace_source(5), "frame-spread") == 0, "pace source 5 is frame-spread (vstack#18)");
	CHECK(strcmp(cb_jxs_out_pace_source(6), "unknown") == 0, "an unknown pace source reads unknown");

	/* the reboot: wanted (enabled=true), the first start failed at t=10 s */
	cb_jxs_out_retry_note(&r, false, 10 * S);
	CHECK(r.fails == 1, "a failed start is counted");
	CHECK(!cb_jxs_out_retry_due(&r, true, false, 10 * S + S), "no retry before 2 s");
	CHECK(cb_jxs_out_retry_due(&r, true, false, 12 * S), "a wanted, inactive output retries 2 s later");
	CHECK(CB_JXS_OUT_RETRY_NS == 2 * S, "the retry period is 2 s");

	/* the network is still down: each failure pushes the next try 2 s on */
	cb_jxs_out_retry_note(&r, false, 12 * S);
	CHECK(r.fails == 2, "a second failure is counted");
	CHECK(!cb_jxs_out_retry_due(&r, true, false, 13 * S), "the next try waits its 2 s");
	CHECK(cb_jxs_out_retry_due(&r, true, false, 14 * S), "and then comes");

	/* never a start while it runs, or after StopOutput (no longer wanted) */
	CHECK(!cb_jxs_out_retry_due(&r, true, true, 100 * S), "an active output is never started");
	CHECK(!cb_jxs_out_retry_due(&r, false, false, 100 * S), "an unwanted (stopped) output is never started");

	/* the network came up: the start succeeds, the state resets */
	cb_jxs_out_retry_note(&r, true, 14 * S);
	CHECK(r.fails == 0 && r.next_ns == 0, "a success resets the retry");
	CHECK(cb_jxs_out_retry_due(&r, true, false, 14 * S), "a reset retry starts at once when it is wanted and down");

	/* the log: one line per distinct error, an outage of the same error logs once */
	char last[CB_JXS_OUT_ERROR_LEN] = "";
	CHECK(cb_jxs_out_error_new(last, sizeof last, "10.77.9.204:7100: Network is unreachable (os error 101)"),
	      "the first error is logged");
	CHECK(!cb_jxs_out_error_new(last, sizeof last, "10.77.9.204:7100: Network is unreachable (os error 101)"),
	      "the same error again is not");
	CHECK(cb_jxs_out_error_new(last, sizeof last, "10.77.9.204:7100: No route to host (os error 113)"),
	      "a different error is logged");
	cb_jxs_out_error_clear(last);
	CHECK(cb_jxs_out_error_new(last, sizeof last, "10.77.9.204:7100: No route to host (os error 113)"),
	      "after a success the next outage is logged again");
	char small[8] = "";
	CHECK(cb_jxs_out_error_new(small, sizeof small, "a long error text") && strlen(small) < sizeof small,
	      "a long error is kept truncated, never past its buffer");
	CHECK(!cb_jxs_out_error_new(small, sizeof small, "a long error text"), "and the same long error is not logged twice");

	/* a LIVE sender that died (deep review of v0.4.14): a panic poisons it (every frame -2), a
	 * panicked send thread or feeder sends no frame whole while frames are handed to it. A send
	 * error is no death: vstack counts a frame with failed sends as sent whole (send_errors only),
	 * so a receiver that is off restarts nothing. */
	uint32_t dead = 0;
	CHECK(!cb_jxs_out_window_dead(&dead, 150, 150, false), "a window that sent frames is alive");
	CHECK(!cb_jxs_out_window_dead(&dead, 0, 0, false), "a window with nothing handed to the sender is no death");
	CHECK(!cb_jxs_out_window_dead(&dead, 150, 0, false), "one window with nothing sent is not yet a death");
	CHECK(cb_jxs_out_window_dead(&dead, 150, 0, false), "two windows in a row with nothing sent is");
	dead = 0;
	CHECK(!cb_jxs_out_window_dead(&dead, 150, 0, false), "a fresh count after a restart");
	CHECK(!cb_jxs_out_window_dead(&dead, 150, 3, false), "a window that sent again resets it");
	CHECK(!cb_jxs_out_window_dead(&dead, 150, 0, false), "so a later stall counts from one again");
	dead = 0;
	CHECK(cb_jxs_out_window_dead(&dead, 1, 1, true), "a poisoned sender is dead at once");
	CHECK(CB_JXS_OUT_DEAD_WINDOWS == 2, "two 5 s windows (10 s) without a frame sent restart the sender");

	/* a sender whose threads are gone hands out no status window at all */
	CHECK(!cb_jxs_out_stats_stale(100 * S, 114 * S, 50), "no window for 14 s is not yet stale");
	CHECK(cb_jxs_out_stats_stale(100 * S, 115 * S, 50), "no window for 15 s while frames are handed to the sender is");
	CHECK(!cb_jxs_out_stats_stale(100 * S, 200 * S, 0), "nothing handed is never stale");
	CHECK(!cb_jxs_out_stats_stale(0, 200 * S, 50), "no start time yet is never stale");

	/* the supervisor's restart of a dead sender is no failed try */
	struct cb_jxs_out_retry rs = {0};
	cb_jxs_out_retry_restart(&rs, 50 * S);
	CHECK(rs.fails == 0, "a restart counts no failed try");
	CHECK(!cb_jxs_out_retry_due(&rs, true, false, 51 * S) && cb_jxs_out_retry_due(&rs, true, false, 52 * S),
	      "and starts the sender again 2 s later");

	/* obs#120 (vstack#38): the resend settings clamp into the library's bounds, 0 = off */
	CHECK(cb_jxs_out_resend_hold_ms(0) == 0 && cb_jxs_out_resend_hold_ms(-5) == 0, "resend hold 0 / below is off");
	CHECK(cb_jxs_out_resend_hold_ms(33) == 33, "resend hold 33 ms is kept");
	CHECK(cb_jxs_out_resend_hold_ms(5000) == 1000, "resend hold past 1000 ms is 1000 (never a failed open)");
	CHECK(cb_jxs_out_resend_cap(0) == 0 && cb_jxs_out_resend_cap(-1) == 0, "resend cap 0 / below is the library's 64");
	CHECK(cb_jxs_out_resend_cap(128) == 128, "resend cap 128 is kept");
	CHECK(cb_jxs_out_resend_cap(100000) == 4096, "resend cap past 4096 is 4096");

	/* obs#124 (vstack#45): the sender scheduling settings clamp into the library's bounds, 0 = as before */
	CHECK(cb_jxs_out_send_slice_100us(0) == 0 && cb_jxs_out_send_slice_100us(-3) == 0,
	      "send slice 0 / below is the kernel's own");
	CHECK(cb_jxs_out_send_slice_100us(3) == 3 && cb_jxs_out_send_slice_100us(255) == 255, "send slice 3 / 255 is kept");
	CHECK(cb_jxs_out_send_slice_100us(256) == 255 && cb_jxs_out_send_slice_100us(100000) == 255,
	      "send slice past 255 is 255 (no uint8 wrap)");
	CHECK(cb_jxs_out_send_fifo_prio(0) == 0 && cb_jxs_out_send_fifo_prio(-1) == 0, "SCHED_FIFO 0 / below is off");
	CHECK(cb_jxs_out_send_fifo_prio(1) == 1 && cb_jxs_out_send_fifo_prio(89) == 89, "SCHED_FIFO 1 / 89 is kept");
	CHECK(cb_jxs_out_send_fifo_prio(90) == 89 && cb_jxs_out_send_fifo_prio(300) == 89,
	      "SCHED_FIFO past 89 is 89 (below the capture's 90, never a failed open)");
	CHECK(cb_jxs_out_send_nice(0) == 0, "send nice 0 is unchanged");
	CHECK(cb_jxs_out_send_nice(-20) == -20 && cb_jxs_out_send_nice(19) == 19 && cb_jxs_out_send_nice(-5) == -5,
	      "send nice -20 / -5 / 19 is kept");
	CHECK(cb_jxs_out_send_nice(-21) == -20 && cb_jxs_out_send_nice(-1000) == -20, "send nice below -20 is -20");
	CHECK(cb_jxs_out_send_nice(20) == 19 && cb_jxs_out_send_nice(1000) == 19, "send nice past 19 is 19");

	/* obs#120/#140/#163: the sender's words come from its own (dropped) status line: the slowest frame's
	 * (vstack#35) from slot_fills=, then the resend and pace words and the rest up to encode_load= and, since
	 * vstack v1.9.22 (vstack#121), the sender's backlog words after it */
	{
		const char *line =
			"jxs send: fps=30.0 bpp=6 auto=on frames=150 slot_fills=0 enc_threads=7 probe_us_avg/max=4.0/5.0"
			" resend_requests=3 resent=17 resend_missed=1 resend_capped=2 resend_fails=4"
			" pace_credit_sends=- pace_restarts=- pace_late_us_max=- pace_train_bytes_max=- (issue 1387)";
		char w[CB_JXS_OUT_RESEND_WORDS_LEN] = "x";
		CHECK(!cb_jxs_out_forward_line(line), "the sender's status line is not forwarded");
		CHECK(cb_jxs_out_resend_words(line, w, sizeof w) &&
			      strcmp(w, "slot_fills=0 enc_threads=7 probe_us_avg/max=4.0/5.0"
					" resend_requests=3 resent=17 resend_missed=1 resend_capped=2 resend_fails=4"
					" pace_credit_sends=- pace_restarts=- pace_late_us_max=- pace_train_bytes_max=-") == 0,
		      "the sender's words are taken whole from slot_fills= on: the slowest frame's (obs#163), resend_* and pace_* (obs#140)");
		/* obs#163: vstack v1.9.22's whole line; every u64 at its maximum, the i64-based ms values at theirs and the
		 * other ms values large still fit */
		const char *full =
			"jxs send: fps=30.0 bpp=8 auto=on bpp_reason=- frames=150 slices=20400 bytes=60000000 dropped_busy=1"
			" in_flight=3/3 first_slice_ms_avg/max=1.40/37.00 encode_ms_avg/max=30.05/97.20 fec_sent=20400 fec_repaired=0"
			" slot_fills=18446744073709551615 enc_threads=255 slow_wait_ms=99999999.99 slow_coded_ms=99999999.99"
			" slow_enc_cpu_ms=99999999.99"
			" slow_send_minflt/majflt/nivcsw=18446744073709551615/18446744073709551615/18446744073709551615"
			" slow_wholeproc_minflt/majflt/nivcsw=18446744073709551615/18446744073709551615/18446744073709551615"
			" probe_us_avg/max=99999999.9/99999999.9"
			" resend_requests=18446744073709551615 resent=18446744073709551615 resend_missed=18446744073709551615"
			" resend_capped=18446744073709551615 resend_fails=18446744073709551615"
			" pace_credit_sends=18446744073709551615 pace_restarts=18446744073709551615 pace_late_us_max=4294967295.0"
			" pace_train_bytes_max=4294967295 datagram=8972 jumbo=on jumbo_ups=18446744073709551615"
			" jumbo_downs=18446744073709551615 jumbo_down=18446744073709551615 probes=18446744073709551615/18446744073709551615"
			" rx_slices_lost=18446744073709551615 rx_bpp_cap=255 rx_late=18446744073709551615 encode_load=99.99"
			" own_backlog_ms_max=922337203685477.6 own_backlogged=18446744073709551615"
			" lateness_ms_avg=-9223372036854776.00 (issue 1387)";
		CHECK(cb_jxs_out_resend_words(full, w, sizeof w) && strncmp(w, "slot_fills=18446744073709551615 ", 32) == 0 &&
			      strstr(w, " slow_wait_ms=99999999.99 slow_coded_ms=99999999.99 slow_enc_cpu_ms=99999999.99 ") &&
			      strstr(w, " probe_us_avg/max=99999999.9/99999999.9 resend_requests=") &&
			      strstr(w, " encode_load=99.99 own_backlog_ms_max=922337203685477.6 own_backlogged=18446744073709551615"
					" lateness_ms_avg=-9223372036854776.00") &&
			      w[strlen(w) - 1] == '0' && !strstr(w, "(issue") &&
			      !strstr(w, "fec_repaired") && !strstr(w, "in_flight"),
		      "v1.9.22's 30 words fit whole with their largest values, from slot_fills= to lateness_ms_avg= (obs#163)");
		strcpy(w, "kept");
		CHECK(!cb_jxs_out_resend_words("jxs send: fps=1 slot_fills=0 (issue 1387) resend_requests=3 resent=1"
					       " resend_missed=0 resend_capped=0 resend_fails=2",
					       w, sizeof w) &&
			      strcmp(w, "kept") == 0,
		      "an (issue N) tail between slot_fills= and the resend run takes nothing (obs#163)");
		CHECK(cb_jxs_out_resend_words("jxs send: fps=1 resend_requests=3 resent=1 resend_missed=0 resend_capped=0"
					      " resend_fails=2 slot_fills=9",
					      w, sizeof w) &&
			      strcmp(w, "resend_requests=3 resent=1 resend_missed=0 resend_capped=0 resend_fails=2 slot_fills=9") == 0,
		      "a slot_fills= after the resend run is not a start: the words start at resend_requests= (obs#163)");
		/* obs#140: vstack#37 reads the pace words; the largest values still fit whole */
		const char *pace =
			"jxs send: fps=30.0 bpp=6 resend_requests=18446744073709551615 resent=18446744073709551615"
			" resend_missed=18446744073709551615 resend_capped=18446744073709551615"
			" resend_fails=18446744073709551615 pace_credit_sends=18446744073709551615"
			" pace_restarts=18446744073709551615 pace_late_us_max=4294967295"
			" pace_train_bytes_max=4294967295 (issue 1387)";
		CHECK(cb_jxs_out_resend_words(pace, w, sizeof w) &&
			      strncmp(w, "resend_requests=18446744073709551615 ", 37) == 0 &&
			      strstr(w, " pace_credit_sends=18446744073709551615 pace_restarts=18446744073709551615"
					" pace_late_us_max=4294967295 pace_train_bytes_max=4294967295") &&
			      w[strlen(w) - 1] == '5' && !strstr(w, "(issue"),
		      "the pace words ride along, largest values whole, never the (issue N) tail (obs#140)");
		const char *off = "jxs send: fps=30.0 resend_requests=- resent=- resend_missed=- resend_capped=- resend_fails=-"
				  " pace_credit_sends=- (issue 1387)";
		CHECK(cb_jxs_out_resend_words(off, w, sizeof w) &&
			      strcmp(w, "resend_requests=- resent=- resend_missed=- resend_capped=- resend_fails=-"
					" pace_credit_sends=-") == 0,
		      "resends off reads five dashes, and the pace word after them");
		CHECK(strcmp(CB_JXS_OUT_RESEND_WORDS_NONE,
			     "slot_fills=- enc_threads=- slow_wait_ms=- slow_coded_ms=- slow_enc_cpu_ms=-"
			     " slow_send_minflt/majflt/nivcsw=-/-/- slow_wholeproc_minflt/majflt/nivcsw=-/-/- probe_us_avg/max=-/-"
			     " resend_requests=- resent=- resend_missed=- resend_capped=- resend_fails=-"
			     " pace_credit_sends=- pace_restarts=- pace_late_us_max=- pace_train_bytes_max=-"
			     " datagram=- jumbo=- jumbo_ups=- jumbo_downs=- jumbo_down=- probes=-"
			     " rx_slices_lost=- rx_bpp_cap=- rx_late=- encode_load=-"
			     " own_backlog_ms_max=- own_backlogged=- lateness_ms_avg=-") == 0,
		      "before the sender's first line all 30 words read - (obs#140, obs#164, obs#163)");
		const char *end = "jxs send: fps=1 resend_requests=9 resent=8 resend_missed=7 resend_capped=6 resend_fails=5";
		CHECK(cb_jxs_out_resend_words(end, w, sizeof w) && strstr(w, "resend_fails=5") && w[strlen(w) - 1] == '5',
		      "the words at the line's very end are taken");
		strcpy(w, "kept");
		CHECK(!cb_jxs_out_resend_words("jxs send: fps=30.0 bpp=6 (issue 1387)", w, sizeof w) && strcmp(w, "kept") == 0,
		      "an older sender's line without them leaves the words untouched");
		CHECK(!cb_jxs_out_resend_words("jxs send: fps=1 resend_requests=3 resent=1", w, sizeof w) &&
			      strcmp(w, "kept") == 0,
		      "a line cut before resend_fails takes nothing");
		CHECK(!cb_jxs_out_resend_words("jxs send: fps=1 resend_requests=3 resend_fails= x", w, sizeof w),
		      "an empty resend_fails value takes nothing");
		char small[16] = "kept";
		CHECK(!cb_jxs_out_resend_words(line, small, sizeof small) && strcmp(small, "kept") == 0,
		      "an out too small takes nothing (never a cut word)");
		CHECK(!cb_jxs_out_resend_words(NULL, w, sizeof w), "NULL line takes nothing");
		strcpy(w, "kept");
		CHECK(!cb_jxs_out_resend_words("jxs send: fps=1 resend_requests=3 (issue 1387) resent=1 resend_missed=0"
					       " resend_capped=0 resend_fails=2 pace_restarts=0",
					       w, sizeof w) &&
			      strcmp(w, "kept") == 0,
		      "an (issue N) tail inside the resend run takes nothing (never logged twice, obs#140 review)");
	}

	printf("%s\n", failures ? "jxs-output-retry: FAILED" : "jxs-output-retry: all checks passed");
	return failures ? 1 : 0;
}
