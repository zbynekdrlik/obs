"""obs#114: soak_void.py on the real first-attempt evidence of the v0.4.66 release (obs#112).

fixtures/soak_void/main: the main proof's attempt 1 (run 46280758432, job 141402533127), a host
stall: underruns 0->47, own_skips 0->10, 795 witnessed stalls. fixtures/soak_void/tag: the tag
run's attempt 1 (run 46280758086, job 141402600369), a peer stall: own_skips 0->1, our counters
flat. fixtures/soak_void/second (obs#180): window 2 of the v0.4.101 tag run (run 51052591702,
attempt 1), measured after window 1 was void: the peer hears OBS's restart as 2.5 s of silence
before the module test's baseline. Three windows of 23.12.2026 (obs#199): fixtures/soak_void/resync
(run 51284483623, attempt 1), one 23 ms stall that also restarted the TX schedule: tx_resyncs 0->1;
fixtures/soak_void/pair (run 51284381628, attempt 1), two re-bootstraps in one second;
fixtures/soak_void/short (run 51284483623, attempt 2, window 2), breaks of 0.35 to 1.02 ms after
stalls under the margin. Their late-wake lines are older than its `oversleep_us` (`slept_late` adds
it). fixtures/soak_void/unfit (obs#202, run 51475235668, attempt 1) is a runner that stalled for 6 ms
or more every 5 s. The peer's status is trimmed to its engine's re-bootstrap
fields, kept when they change.
"""

import json
import os
import re
import sys
import tempfile
import unittest

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import soak_void as sv  # noqa: E402

HERE = os.path.dirname(os.path.abspath(__file__))
WINDOWS = {
    "main": (1795968509847, 1795969130338),
    "tag": (1795968246845, 1795968867331),
    "second": (1797942847900, 1797943468700),
    "resync": (1798014505635, 1798015126098),
    "pair": (1798014126693, 1798014747244),
    "short": (1798016733889, 1798017354461),
    "unfit": (1798073711743, 1798074332175),
}


def load(kind):
    d = os.path.join(HERE, "fixtures", "soak_void", kind)

    def lines(name):
        with open(os.path.join(d, name), encoding="utf-8", errors="replace") as f:
            return f.read().splitlines()

    return {n: lines(n + ".log") for n in ("soak", "peer", "peer-status", "stall")}


def judge(ev, kind, test_rc=1, **change):
    ev = {**ev, **change}
    a, b = WINDOWS[kind]
    return sv.judge(ev["soak"], ev["peer"], ev["peer-status"], ev["stall"], a, b, test_rc)


def with_fails(soak, extra=(), drop_fails=False):
    """The soak log with FAIL lines added (or all dropped) and its summary line kept true."""
    out = [l for l in soak if not (drop_fails and l.startswith("FAIL: ")) and not sv.SUMMARY.match(l)]
    out += list(extra)
    out.append(f"soak: {sum(1 for l in out if l.startswith('FAIL: '))} failure(s)")
    return out


def rise(soak, name, before, after):
    return [
        re.sub(rf"{name}(=?) did not rise \(\d+ then \d+", rf"{name}\1 did not rise ({before} then {after}", l)
        if f"{name}= did not rise" in l or f"the peer's {name} did not rise" in l
        else l
        for l in soak
    ]


def slept_late(soak, short_of_us=0):
    """dante-input's late-wake lines with the field obs#199 added: the sleep returned as late as
    the wake, less `short_of_us`."""
    return [
        re.sub(
            r"(a late wake at \S+ behind )(\d+)( us \([^)]*\) \(obs#71\))$",
            lambda m: f"{m.group(0)} oversleep_us={int(m.group(2)) - short_of_us}",
            line,
        )
        for line in soak
    ]


class Void(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.main = load("main")
        cls.tag = load("tag")
        cls.second = load("second")
        cls.resync = load("resync")
        cls.pair = load("pair")
        cls.short = load("short")
        cls.unfit = load("unfit")

    def test_the_host_stall_window_is_void_with_every_re_bootstrap_explained(self):
        void, why = judge(self.main, "main")
        self.assertTrue(void, why)
        self.assertTrue(why.startswith("VOID (own_skips 0->10, underruns 0->47): "), why)
        # 8 watch lines of ours (9 re-bootstraps) and the peer's 10, each named
        self.assertEqual(why.count("ours at "), 8)
        self.assertEqual(why.count("peer at "), 10)

    def test_the_peer_stall_window_is_void(self):
        void, why = judge(self.tag, "tag")
        self.assertTrue(void, why)
        self.assertEqual(why, "VOID (own_skips 0->1): peer at 1795968589675: re-bootstrap in a witnessed host stall")

    def test_the_restart_before_a_second_window_s_baseline_is_not_its_tone_break(self):
        void, why = judge(self.second, "second")
        self.assertFalse(void)
        self.assertNotIn("2517.85 ms", why)
        # what the window itself holds still stands
        self.assertIn("a 1392 us block with no host stall witnessed that second", why)
        self.assertIn("tone break at 1797942945992 (0.35 ms, silence): no re-bootstrap or peer skip beside it", why)

    def test_a_second_window_with_runner_stalls_only_is_void(self):
        # the same window without its unproven block and its unplaced breaks: one break stays, on
        # both channels, beside our re-bootstrap of 12:35:50
        unplaced = ("12:35:45.99", "12:37:57.66", "12:38:01.51", "12:39:21.27")
        peer = [l for l in self.second["peer"] if not any(t in l for t in unplaced)]
        soak = [l for l in self.second["soak"] if not ("engine pump lost or overran" in l and "T12:39:20.295" in l)]
        soak = rise(soak, "tone_gaps", 2, 4)
        void, why = judge(self.second, "second", soak=soak, peer=peer)
        self.assertTrue(void, why)

    def test_a_long_break_after_the_baseline_of_a_second_window_stands(self):
        peer = self.second["peer"] + [self.brk("2026-12-22T12:36:00.000000", 2517.85)]
        void, why = judge(self.second, "second", peer=peer)
        self.assertFalse(void)
        self.assertIn("2517.85 ms, longer than a re-bootstrap explains", why)

    def test_a_window_without_a_baseline_line_starts_where_it_was_told(self):
        soak = [l for l in self.second["soak"] if " s from here (skew" not in l]
        void, why = judge(self.second, "second", soak=soak)
        self.assertFalse(void)
        self.assertIn("2517.85 ms, longer than a re-bootstrap explains", why)

    def test_our_re_bootstrap_before_the_baseline_excuses_no_break(self):
        # main's baseline is the status line of 16:08:48.875: a re-bootstrap 100 ms before it is not
        # judged, so a 30 ms break right after it has no evidence
        wake = "[200] 2026-11-29T16:08:48.876Z dante-input pump: a late wake at 2026-11-29T16:08:48.775Z behind 6500 us (re-bootstrapped: blocks lost) (obs#71)"
        soak = with_fails([wake] + self.main["soak"], ["FAIL: soak: the peer's tone_gaps did not rise (0 then 1)"])
        peer = self.main["peer"] + [self.brk("2026-11-29T16:08:48.895000", 30.0)]
        void, why = judge(self.main, "main", soak=soak, peer=peer)
        self.assertFalse(void)
        self.assertIn("(30.00 ms, silence): no re-bootstrap or peer skip beside it", why)

    @staticmethod
    def early_peer_wake(status, rebootstraps_from):
        """The peer re-bootstraps at 16:08:48.775 with no oversleep; every status from the clock
        time `rebootstraps_from` on counts it."""
        wake = {"behind_us": 6500, "oversleep_us": 10, "rebootstrap": 1, "unix_ms": 1795968528775}
        out, last = [], None
        for line in status:
            at, _, text = line.partition(" ")
            st = json.loads(text)
            if at < rebootstraps_from:
                last = st
            else:
                if last is not None:
                    out.append(f"{rebootstraps_from} " + Void.counted(last, wake))
                    last = None
                line = f"{at} " + Void.counted(st, wake)
            out.append(line)
        return out

    @staticmethod
    def counted(status, wake):
        e = status["device"]["engine"]
        e = {
            "rebootstraps": e["rebootstraps"] + 1,
            "rebootstraps_late": e["rebootstraps_late"] + 1,
            "late_wakes_recent": e["late_wakes_recent"] + [wake],
        }
        return json.dumps({"device": {"engine": e}})

    def test_a_peer_re_bootstrap_before_the_baseline_excuses_no_break(self):
        status = self.early_peer_wake(self.main["peer-status"], "16:08:48.800000000")
        soak = with_fails(self.main["soak"], ["FAIL: soak: the peer's tone_gaps did not rise (0 then 1)"])
        peer = self.main["peer"] + [self.brk("2026-11-29T16:08:48.895000", 30.0)]
        void, why = judge(self.main, "main", soak=soak, peer=peer, **{"peer-status": status})
        self.assertFalse(void)
        self.assertIn("(30.00 ms, silence): no re-bootstrap or peer skip beside it", why)

    def test_a_peer_re_bootstrap_first_read_after_the_baseline_is_judged(self):
        status = self.early_peer_wake(self.main["peer-status"], "16:08:49.500000000")
        void, why = judge(self.main, "main", **{"peer-status": status})
        self.assertFalse(void)
        self.assertIn("peer at 1795968528775: re-bootstrap (6500 us behind, oversleep 10 us) not the scheduler's", why)

    def test_a_peer_skip_before_the_baseline_excuses_no_break(self):
        skip = "2026-11-29T16:08:48.825000Z  WARN " + sv.sv.PUMP_WARNING + ' device="ci-peer" rebootstraps=1 missed=6'
        self.assertEqual(sv.sv.peer_skips([skip]), [1795968528825])
        peer = self.main["peer"] + [skip, self.brk("2026-11-29T16:08:48.915000", 0.02, kind="misplaced")]
        soak = with_fails(self.main["soak"], ["FAIL: soak: the peer's tone_gaps did not rise (0 then 1)"])
        void, why = judge(self.main, "main", soak=soak, peer=peer)
        self.assertFalse(void)
        self.assertIn("(0.02 ms, misplaced): no re-bootstrap or peer skip beside it", why)

    def test_a_status_just_before_a_midnight_baseline_leads_the_window(self):
        midnight = sv.day_of(1795968509847) + 86_400_000
        st = '{"device":{"engine":{"rebootstraps":%d}}}'
        lines = ["23:59:59.700000000 " + st % 0, "00:00:01.000000000 " + st % 1]
        got = sv.peer_statuses(lines, midnight, midnight + 200, midnight + 5000)
        self.assertEqual([at - midnight for at, _ in got], [-300, 1000])

    def test_the_window_never_starts_before_it_was_told(self):
        self.assertEqual(sv.baseline_ms(self.main["soak"], 1795968528875 + 5000), 1795968528875 + 5000)
        self.assertEqual(sv.baseline_ms(self.main["soak"], 0), 1795968528875)

    def test_underruns_that_the_re_bootstraps_do_not_account_for_stand(self):
        soak = [l.replace("underruns= did not rise (0 then 47)", "underruns= did not rise (0 then 48)") for l in self.main["soak"]]
        void, why = judge(self.main, "main", soak=soak)
        self.assertFalse(void)
        self.assertIn("underruns rose 48, the re-bootstraps lost 47 blocks", why)

    def test_a_failure_that_is_not_a_counter_rise_stands(self):
        void, why = judge(self.main, "main", soak=with_fails(self.main["soak"], ["FAIL: no status line after the window"]))
        self.assertFalse(void)
        self.assertIn("a failure that is not a counter rise", why)

    def test_a_rise_with_no_re_bootstrap_stands(self):
        soak = [l for l in self.tag["soak"] if "engine pump lost or overran" not in l]
        soak = with_fails(soak, ["FAIL: soak: rx_holes= did not rise (0 then 3)"])
        flat = [self.tag["peer-status"][0], self.tag["peer-status"][0]]
        void, why = judge(self.tag, "tag", soak=soak, **{"peer-status": flat})
        self.assertFalse(void)
        self.assertEqual(why, "no pump re-bootstrapped: the rise is not a runner stall")

    def late_within(self, behind=9000, oversleep=8900, stall=9.0, break_at="2026-11-29T16:09:30.005000", ms=4.0):
        """obs#210, dlink v1.0.7: our pump `behind` us late, over W and within `rx_margin`: no
        re-bootstrap, no watch line, nothing lost by the pump. The same stall made packets late,
        so the peer heard a short silence. The peer's pump did not re-bootstrap."""
        soak = [l for l in self.tag["soak"] if "engine pump lost or overran" not in l and "a late wake" not in l]
        soak.append(
            f"[200] 2026-11-29T16:09:30.100Z dante-input pump: a late wake at 2026-11-29T16:09:30.000Z behind {behind} us "
            f"(within the margin) (obs#71) oversleep_us={oversleep}"
        )
        soak = with_fails(soak, ["FAIL: soak: the peer's tone_gaps did not rise (0 then 1)"], drop_fails=True)
        first = self.tag["peer-status"][0]
        flat = [first, "16:10:00.000000000 " + first.partition(" ")[2]]
        peer = [l for l in self.tag["peer"] if not sv.sv.BREAK.search(l)] + [self.brk(break_at, ms)]
        seen = [f"16:09:30.000000 stall {stall} ms"] if stall else []
        return judge(self.tag, "tag", soak=soak, peer=peer, stall=seen, **{"peer-status": flat})

    def test_a_stall_past_our_margin_without_a_re_bootstrap_is_void(self):
        void, why = self.late_within()
        self.assertTrue(void, why)
        self.assertIn("ours at 1795968570000: 9000 us behind, within rx_margin", why)
        self.assertIn("right after a 9.0 ms stall", why)

    def test_its_own_sleep_is_evidence_without_the_witness(self):
        void, why = self.late_within(stall=None)
        self.assertTrue(void, why)

    def test_a_wake_past_our_margin_with_no_runner_evidence_opens_no_void(self):
        void, why = self.late_within(oversleep=100, stall=None)
        self.assertFalse(void)
        self.assertEqual(why, "no pump re-bootstrapped: the rise is not a runner stall")

    def test_a_witness_beside_a_wake_whose_sleep_was_on_time_opens_no_void(self):
        # the time went to our own work before the sleep: the overlapping stall is a coincidence
        void, why = self.late_within(oversleep=10)
        self.assertFalse(void)
        self.assertEqual(why, "no pump re-bootstrapped: the rise is not a runner stall")

    def test_a_wake_within_our_margin_opens_no_void(self):
        void, why = self.late_within(behind=5900, oversleep=5900)
        self.assertFalse(void)
        self.assertEqual(why, "no pump re-bootstrapped: the rise is not a runner stall")

    def test_a_wake_past_our_margin_excuses_no_break_that_the_stall_does_not_explain(self):
        # 100 ms after the wake, and a silence longer than the stall can make: our pump carries no TX
        for late in ({"break_at": "2026-11-29T16:09:30.104000"}, {"break_at": "2026-11-29T16:09:30.009000", "ms": 8.0}):
            void, why = self.late_within(**late)
            self.assertFalse(void)
            self.assertIn("no re-bootstrap or peer skip beside it", why)

    def test_a_peer_re_bootstrap_without_runner_evidence_stands(self):
        # no witness, and the peer's own wake without its sleep's oversleep
        status = [l.replace('"oversleep_us":', '"oversleep_was":') for l in self.tag["peer-status"]]
        void, why = judge(self.tag, "tag", stall=[], **{"peer-status": status})
        self.assertFalse(void)
        self.assertIn("peer at 1795968589675: re-bootstrap (6031 us behind, oversleep None us) not the scheduler's", why)

    def test_our_re_bootstrap_on_a_clock_event_stands(self):
        soak = [
            l.replace("cause=late behind_max_us=6760", "cause=late+clock_back behind_max_us=6760") for l in self.main["soak"]
        ]
        void, why = judge(self.main, "main", soak=soak)
        self.assertFalse(void)
        self.assertIn("not caused by a late wake alone (cause=late+clock_back)", why)

    def test_our_re_bootstraps_with_no_witness_and_no_peer_hold_stand(self):
        # the two re-bootstraps of 16:18:05 share a line: only the witness or the peer can explain them
        status = [l.replace('"oversleep_us":', '"oversleep_was":') for l in self.main["peer-status"]]
        void, why = judge(self.main, "main", stall=[], **{"peer-status": status})
        self.assertFalse(void)
        self.assertIn("ours at 1795969085872: 2 re-bootstrap(s)", why)

    def test_a_tone_break_of_ours_stands(self):
        # a 50 ms silence reported at 16:13:00 UTC: no pump wake or TX restart near it
        brk = (
            "2026-11-29T16:13:00.000000Z  WARN dstack::peer::tone: dstack-dev peer: a tone break "
            "rx_channel=1 samples=4800 ms=50.0 gaps=1 kind=silence"
        )
        void, why = judge(self.main, "main", peer=self.main["peer"] + [brk])
        self.assertFalse(void)
        self.assertIn("tone break at 1795968780000 (50.00 ms, silence): no re-bootstrap or peer skip beside it", why)

    @staticmethod
    def brk(at_iso, ms, channel=1, kind="silence"):
        return (
            f"{at_iso}Z  WARN dstack::peer::tone: dstack-dev peer: a tone break rx_channel={channel} "
            f"samples={int(ms * 96)} ms={ms} gaps=1 kind={kind}"
        )

    def test_a_tone_break_beside_a_late_wake_within_the_margin_stands(self):
        # 16:09:00.581: our pump woke 2906 us late and lost nothing; a 50 ms silence starting
        # 151 ms after it is no runner evidence
        peer = self.main["peer"] + [self.brk("2026-11-29T16:09:00.782000", 50.0)]
        void, why = judge(self.main, "main", peer=peer, soak=rise(with_fails(self.main["soak"], ["FAIL: soak: the peer's tone_gaps did not rise (0 then 1)"]), "tone_gaps", 0, 1))
        self.assertFalse(void)
        self.assertIn("no re-bootstrap or peer skip beside it", why)

    def test_a_tone_break_beside_our_re_bootstrap_is_void(self):
        # 16:10:17.339: our pump re-bootstrapped 6760 us late (its sleep the scheduler's); the
        # peer hears the lost blocks as a silence starting just after
        peer = self.main["peer"] + [self.brk("2026-11-29T16:10:17.400000", 30.0)]
        soak = with_fails(self.main["soak"], ["FAIL: soak: the peer's tone_gaps did not rise (0 then 1)"])
        void, why = judge(self.main, "main", peer=peer, soak=soak)
        self.assertTrue(void, why)
        self.assertIn("tone break at 1795968617400: beside a re-bootstrap", why)

    def test_more_tone_gaps_than_logged_breaks_stand(self):
        soak = with_fails(self.main["soak"], ["FAIL: soak: the peer's tone_gaps did not rise (0 then 99)"])
        void, why = judge(self.main, "main", soak=soak)
        self.assertFalse(void)
        self.assertIn("tone_gaps rose 99, the peer logged 0 channel tone break line(s)", why)

    def test_a_break_on_both_channels_beside_our_re_bootstrap_is_void(self):
        # tone_gaps sums both RX channels: one break heard on both is 2 gaps, 2 lines
        peer = self.main["peer"] + [
            self.brk("2026-11-29T16:10:17.400000", 30.0, 1),
            self.brk("2026-11-29T16:10:17.400010", 30.0, 2),
        ]
        soak = with_fails(self.main["soak"], ["FAIL: soak: the peer's tone_gaps did not rise (0 then 2)"])
        void, why = judge(self.main, "main", peer=peer, soak=soak)
        self.assertTrue(void, why)

    def test_a_long_break_on_one_channel_is_not_hidden_by_the_other_channel_s_short_one(self):
        peer = self.main["peer"] + [
            # reported together, 30 us apart: a merge by time would judge only the first's 50 ms
            self.brk("2026-11-29T16:10:17.450000", 50.0, 1),
            self.brk("2026-11-29T16:10:17.450030", 2000.0, 2),
        ]
        soak = with_fails(self.main["soak"], ["FAIL: soak: the peer's tone_gaps did not rise (0 then 2)"])
        void, why = judge(self.main, "main", peer=peer, soak=soak)
        self.assertFalse(void)
        self.assertIn("2000.00 ms, longer than a re-bootstrap explains", why)

    def test_a_long_break_beside_a_re_bootstrap_stands(self):
        # a 1 s silence starting 100 ms after the 16:10:17.339 re-bootstrap: a dropout of its own
        peer = self.main["peer"] + [self.brk("2026-11-29T16:10:18.439000", 1000.0)]
        soak = with_fails(self.main["soak"], ["FAIL: soak: the peer's tone_gaps did not rise (0 then 1)"])
        void, why = judge(self.main, "main", peer=peer, soak=soak)
        self.assertFalse(void)
        self.assertIn("1000.00 ms, longer than a re-bootstrap explains (100 ms)", why)

    def test_a_silence_beside_a_peer_skip_stands(self):
        # only a 2-sample misplaced break is the peer's own skip (dstack#358); a silence there is not
        peer = self.tag["peer"] + [self.brk("2026-11-29T16:09:49.600000", 20.0)]
        soak = with_fails(self.tag["soak"], ["FAIL: soak: the peer's tone_gaps did not rise (0 then 1)"])
        void, why = judge(self.tag, "tag", peer=peer, soak=soak)
        self.assertFalse(void, why)
        self.assertIn("no re-bootstrap or peer skip beside it", why)


    def test_a_counter_a_re_bootstrap_does_not_explain_stands(self):
        extra = ["FAIL: soak: rx_holes= did not rise (0 then 500)", "FAIL: soak: tx_resyncs= did not rise (0 then 40)"]
        void, why = judge(self.main, "main", soak=with_fails(self.main["soak"], extra))
        self.assertFalse(void)
        self.assertIn("risen counters a re-bootstrap does not explain: rx_holes, tx_resyncs", why)

    def test_a_crash_is_never_void(self):
        void, why = judge(self.main, "main", test_rc=139)
        self.assertFalse(void)
        self.assertEqual(why, "the module test exited 139, not 1 (failed checks): never void")
        # an exit code of 1 but no summary line (a crash the shell turned into 1)
        soak = [l for l in self.main["soak"] if not sv.SUMMARY.match(l)]
        void, why = judge(self.main, "main", soak=soak + ["Segmentation fault"])
        self.assertFalse(void)
        self.assertIn("did not end normally", why)

    def test_more_own_skips_than_peer_re_bootstraps_stand(self):
        void, why = judge(self.main, "main", soak=rise(self.main["soak"], "own_skips", 0, 11))
        self.assertFalse(void)
        self.assertIn("own_skips rose more than the peer's 10 re-bootstrap(s)", why)

    def test_a_peer_re_bootstrap_that_was_not_a_late_wake_stands(self):
        status = [l.replace('"rebootstraps_late":1', '"rebootstraps_late":0') for l in self.tag["peer-status"]]
        void, why = judge(self.tag, "tag", **{"peer-status": status})
        self.assertFalse(void)
        self.assertIn("peer: 1 of 1 re-bootstraps were not late wakes", why)

    def test_a_peer_re_bootstrap_missing_from_its_late_wakes_stands(self):
        status = [re.sub(r'"rebootstrap":1', '"rebootstrap":0', l) for l in self.tag["peer-status"]]
        void, why = judge(self.tag, "tag", **{"peer-status": status})
        self.assertFalse(void)
        self.assertIn("peer: 1 re-bootstraps rose, 0 in its recent late wakes", why)

    def test_a_peer_wake_its_sleep_does_not_explain_stands_though_the_witness_overlaps(self):
        # the tag run's peer wake is in a witnessed stall; its own sleep returned on time
        status = [l.replace('"oversleep_us":6039', '"oversleep_us":100') for l in self.tag["peer-status"]]
        void, why = judge(self.tag, "tag", **{"peer-status": status})
        self.assertFalse(void)
        self.assertIn("not the scheduler's", why)

    def test_our_lone_wake_whose_sleep_was_short_stands(self):
        # 16:10:18's lone re-bootstrap: its oversleep cut to 6100 us: past the 6 ms margin but 660 us short of its lateness (time went to work before the
        # sleep), no witness, no peer hold
        soak = [l.replace("behind_max_us=6760 oversleep_max_us=6767", "behind_max_us=6760 oversleep_max_us=6100") for l in self.main["soak"]]
        status = [l.replace('"oversleep_us":', '"oversleep_was":') for l in self.main["peer-status"]]
        void, why = judge(self.main, "main", soak=soak, stall=[], **{"peer-status": status})
        self.assertFalse(void)
        self.assertIn("ours at 1795968618115: 1 re-bootstrap(s) (6760 us behind, oversleep 6100 us)", why)

    def test_a_peer_wake_without_its_own_oversleep_holds_nothing_of_ours(self):
        # 16:18:05.824: our second wake is explained only by the peer's wake at the same instant;
        # with that wake's oversleep short it explains nothing
        status = [l.replace('"oversleep_us":6271', '"oversleep_us":10') for l in self.main["peer-status"]]
        void, why = judge(self.main, "main", **{"peer-status": status})
        self.assertFalse(void)
        self.assertIn("ours at 1795969085872: 2 re-bootstrap(s)", why)

    def test_an_unmeasured_pump_second_stands(self):
        soak = [l.replace(" oversleep_max_us=6767", "") for l in self.main["soak"]]
        void, why = judge(self.main, "main", soak=soak)
        self.assertFalse(void)
        self.assertIn("UNMEASURED late wake", why)

    def test_a_window_across_utc_midnight_reads_its_after_midnight_evidence(self):
        day = sv.day_of(1795968509847) + 86_400_000
        self.assertEqual(sv.after_midnight(day - 86_400_000 + 1000, day - 5000), day + 1000)
        self.assertEqual(sv.after_midnight(day - 3000, day - 5000), day - 3000)

    # obs#199 A: a stall long enough to restart the TX schedule

    def test_a_stall_that_restarted_the_tx_schedule_is_void(self):
        void, why = judge(self.resync, "resync")
        self.assertTrue(void, why)
        self.assertIn("tx_resyncs 0->1", why)
        self.assertIn("our TX schedule restart at 1798014813814: 2191 frames late, its sleep returned 23042 us late", why)

    def test_a_tx_resync_without_a_schedule_restart_stands(self):
        soak = [l for l in self.resync["soak"] if "the TX schedule starts again" not in l]
        void, why = judge(self.resync, "resync", soak=soak)
        self.assertFalse(void)
        self.assertIn("risen counters a re-bootstrap does not explain: tx_resyncs", why)

    def test_more_tx_resyncs_than_schedule_restarts_stand(self):
        void, why = judge(self.resync, "resync", soak=rise(self.resync["soak"], "tx_resyncs", 0, 2))
        self.assertFalse(void)
        self.assertIn("risen counters a re-bootstrap does not explain: tx_resyncs", why)

    def test_a_schedule_restart_its_sleep_does_not_explain_stands(self):
        # 2191 frames are 22823 us: a sleep 600 us short of that leaves time to our own work, and an
        # unmeasured one proves nothing
        for over in ("22200", "-"):
            soak = [l.replace("oversleep_us=23042", f"oversleep_us={over}") for l in self.resync["soak"]]
            void, why = judge(self.resync, "resync", soak=soak)
            self.assertFalse(void)
            self.assertIn("risen counters a re-bootstrap does not explain: tx_resyncs", why)

    def test_a_schedule_restart_before_the_baseline_explains_nothing(self):
        soak = [
            l.replace("2026-12-23T08:33:33.814Z dante-input dlink:  WARN dstack::media::tx::schedule", "2026-12-23T08:28:30.000Z dante-input dlink:  WARN dstack::media::tx::schedule")
            for l in self.resync["soak"]
        ]
        void, why = judge(self.resync, "resync", soak=soak)
        self.assertFalse(void)
        self.assertIn("risen counters a re-bootstrap does not explain: tx_resyncs", why)

    def test_a_schedule_restart_minutes_before_the_resync_explains_nothing(self):
        soak = [
            l.replace("2026-12-23T08:33:33.814Z dante-input dlink:  WARN dstack::media::tx::schedule", "2026-12-23T08:30:00.000Z dante-input dlink:  WARN dstack::media::tx::schedule")
            for l in self.resync["soak"]
        ]
        void, why = judge(self.resync, "resync", soak=soak)
        self.assertFalse(void)
        self.assertIn("risen counters a re-bootstrap does not explain: tx_resyncs", why)

    def test_one_stall_logged_on_two_flow_slots_is_one_restart(self):
        line = next(l for l in self.resync["soak"] if "the TX schedule starts again" in l)
        soak = [l.replace(" tx_resyncs=1 ", " tx_resyncs=2 ") for l in self.resync["soak"]]
        soak = rise([*soak, line.replace("slot=0", "slot=1")], "tx_resyncs", 0, 2)
        void, why = judge(self.resync, "resync", soak=soak)
        self.assertFalse(void)
        self.assertIn("risen counters a re-bootstrap does not explain: tx_resyncs", why)

    def test_a_resync_the_baseline_line_already_shows_is_no_step_of_the_window(self):
        base = sv.baseline_ms(self.resync["soak"], WINDOWS["resync"][0])
        soak, shown = [], 0
        for l in self.resync["soak"]:
            m = sv.TX_RESYNCS.search(l)
            if m and sv.sv.utc_ms(m.group(1)) >= base:
                shown += sv.sv.utc_ms(m.group(1)) == base
                l = l.replace(f"tx_resyncs={m.group(2)}", f"tx_resyncs={int(m.group(2)) + 1}")
            soak.append(l)
        self.assertEqual(shown, 1)
        void, why = judge(self.resync, "resync", soak=rise(soak, "tx_resyncs", 1, 2))
        self.assertTrue(void, why)

    # obs#199 B: two re-bootstraps in one second

    def test_two_re_bootstraps_in_a_second_each_with_its_own_late_sleep_are_void(self):
        void, why = judge(self.pair, "pair", soak=slept_late(self.pair["soak"]))
        self.assertTrue(void, why)
        self.assertIn("ours at 1798014263988: 2 re-bootstrap(s), each wake's own sleep returned that late", why)

    def test_two_re_bootstraps_without_their_own_sleep_stand(self):
        # as recorded: the watch line has one oversleep for both; 600 us short: our work before it
        for soak in (self.pair["soak"], slept_late(self.pair["soak"], 600)):
            void, why = judge(self.pair, "pair", soak=soak)
            self.assertFalse(void)
            self.assertIn("ours at 1798014263988: 2 re-bootstrap(s)", why)

    def test_two_re_bootstraps_with_one_wake_not_listed_stand(self):
        soak = [l for l in slept_late(self.pair["soak"]) if "a late wake at 2026-12-23T08:24:23.809Z" not in l]
        void, why = judge(self.pair, "pair", soak=soak)
        self.assertFalse(void)
        self.assertIn("(1 of its wakes listed)", why)

    def test_a_re_bootstrap_is_not_explained_by_another_wake(self):
        # the watch line of 08:23:40.988 now says 9000 us behind and 6500 us overslept: 2.5 ms went
        # to our own work. A well explained wake in the 2 s before it, on either side of the
        # baseline, is not its wake
        soak = [
            l.replace("behind_max_us=6135 oversleep_max_us=6144", "behind_max_us=9000 oversleep_max_us=6500")
            if "T08:23:40.988" in l
            else l
            for l in slept_late(self.pair["soak"])
            if "a late wake at 2026-12-23T08:23:40.047Z" not in l
        ]
        other = "[200] 2026-12-23T08:23:46.000Z dante-input pump: a late wake at 2026-12-23T08:23:39.500Z behind 6300 us (re-bootstrapped: blocks lost) (obs#71) oversleep_us=6300"
        void, why = judge(self.pair, "pair", soak=[*soak, other], stall=[])
        self.assertFalse(void)
        self.assertIn("ours at 1798014220988: 1 re-bootstrap(s) (9000 us behind, oversleep 6500 us)", why)

    def test_a_pair_whose_largest_wake_is_not_the_line_s_stands(self):
        soak = [l.replace("behind_max_us=6739 oversleep_max_us=6744", "behind_max_us=9000 oversleep_max_us=6744") for l in slept_late(self.pair["soak"])]
        void, why = judge(self.pair, "pair", soak=soak)
        self.assertFalse(void)
        self.assertIn("ours at 1798014263988: 2 re-bootstrap(s) (9000 us behind", why)

    def test_a_wake_before_the_baseline_does_not_stand_in_for_one_of_a_pair(self):
        # the baseline moved to 08:24:22.900, with a well explained wake just before it. An honest
        # pair is void; one whose second wake is half our own work is not, though the wake before
        # the baseline is explained
        def pair_with(second):
            soak = []
            for l in slept_late(self.pair["soak"]):
                if l.startswith("soak: 600 s from here"):
                    soak.append("[300] 2026-12-23T08:24:22.900Z baseline")
                if "a late wake at 2026-12-23T08:24:23.809Z" in l:
                    soak.append(l.replace("08:24:23.809Z", "08:24:22.500Z").replace("6135", "6300"))
                    l = l.replace("6135", "6739")
                elif "a late wake at 2026-12-23T08:24:23.845Z" in l:
                    l = l.replace("behind 6739", "behind 6200").replace("oversleep_us=6739", f"oversleep_us={second}")
                soak.append(l)
            return judge(self.pair, "pair", soak=rise(soak, "underruns", 0, 18), stall=[])

        void, why = pair_with(6200)
        self.assertTrue(void, why)
        void, why = pair_with(3000)
        self.assertFalse(void)
        self.assertIn("ours at 1798014263988: 2 re-bootstrap(s)", why)

    # obs#199 C: a stall under the margin still makes packets late

    def test_short_silences_right_after_a_stall_are_void(self):
        void, why = judge(self.short, "short", soak=slept_late(self.short["soak"]))
        self.assertTrue(void, why)
        self.assertIn("tone break at 1798016981060: right after a 6.8 ms stall", why)

    def test_a_late_wake_of_ours_without_its_own_sleep_explains_no_silence(self):
        # as recorded, two breaks have only our wakes of 09:06:40.980 and 09:11:41.422 beside them
        for soak in (self.short["soak"], slept_late(self.short["soak"], 600)):
            void, why = judge(self.short, "short", soak=soak)
            self.assertFalse(void)
            self.assertEqual(
                [p for p in why.replace("the rise stands: ", "").split("; ")],
                [
                    f"tone break at {at} ({ms} ms, silence): no re-bootstrap or peer skip beside it"
                    for at, ms in ((1798016800982, "1.02"),) * 2 + ((1798017101424, "0.69"),) * 2
                ],
            )

    def short_with(self, *breaks):
        n = 22 + len(breaks)
        soak = rise(slept_late(self.short["soak"]), "tone_gaps", 2, 2 + n)
        return judge(self.short, "short", soak=soak, peer=self.short["peer"] + list(breaks))

    def test_a_silence_longer_than_its_stall_stands(self):
        # the witness's stall of 09:09:41.059 lasted 6.79 ms
        void, why = self.short_with(self.brk("2026-12-23T09:09:41.067500", 7.0))
        self.assertFalse(void)
        self.assertIn("(7.00 ms, silence): no re-bootstrap or peer skip beside it", why)

    def test_a_silence_longer_than_what_the_stall_can_make_late_stands(self):
        # a packet has about 4 ms left, so the 6.79 ms stall silences 2.79 ms at most; a longer one
        # is a latency margin lost elsewhere
        void, why = self.short_with(self.brk("2026-12-23T09:09:41.064000", 3.0))
        self.assertFalse(void)
        self.assertIn("(3.00 ms, silence): no re-bootstrap or peer skip beside it", why)
        void, why = self.short_with(self.brk("2026-12-23T09:09:41.063000", 2.5))
        self.assertTrue(void, why)

    def test_a_silence_a_little_after_a_stall_stands(self):
        void, why = self.short_with(self.brk("2026-12-23T09:09:41.068000", 1.0))
        self.assertFalse(void)
        self.assertIn("(1.00 ms, silence): no re-bootstrap or peer skip beside it", why)

    def test_a_silence_before_a_stall_ends_stands(self):
        void, why = self.short_with(self.brk("2026-12-23T09:09:41.056000", 1.0))
        self.assertFalse(void)
        self.assertIn("(1.00 ms, silence): no re-bootstrap or peer skip beside it", why)

    def test_a_silence_after_a_stall_too_short_to_lose_a_packet_stands(self):
        # the witness's stall of 09:06:41.258 lasted 3.72 ms
        void, why = self.short_with(self.brk("2026-12-23T09:06:41.260000", 1.0))
        self.assertFalse(void)
        self.assertIn("(1.00 ms, silence): no re-bootstrap or peer skip beside it", why)

    def test_a_misplaced_break_after_a_stall_stands(self):
        void, why = self.short_with(self.brk("2026-12-23T09:09:41.061000", 1.0, kind="misplaced"))
        self.assertFalse(void)
        self.assertIn("(1.00 ms, misplaced): no re-bootstrap or peer skip beside it", why)

    # obs#202: a runner that stalls all the time judges nothing

    LONG = re.compile(r" stall (\d+(?:\.\d+)?) ms")

    def unfit_stalls(self, keep):
        """The window's witness lines with only `keep` of the stalls of 6 ms or more."""
        base = sv.baseline_ms(self.unfit["soak"], WINDOWS["unfit"][0])
        out, kept = [], 0
        for l in self.unfit["stall"]:
            m = self.LONG.search(l)
            if m and float(m.group(1)) >= 6 and sv.sv.stalls([l], sv.day_of(base))[0][0] >= base:
                kept += 1
                if kept > keep:
                    continue
            out.append(l)
        self.assertGreater(kept, keep)
        return out

    def test_a_window_on_an_unfit_runner_is_void(self):
        void, why = judge(self.unfit, "unfit")
        self.assertTrue(void, why)
        self.assertIn("the runner was unfit: ", why)

    def test_a_runner_under_the_limit_is_judged_by_its_evidence(self):
        void, why = judge(self.unfit, "unfit", stall=self.unfit_stalls(60))
        self.assertTrue(void, why)
        self.assertIn("the runner was unfit: 60 stalls of 6 ms or more", why)
        void, why = judge(self.unfit, "unfit", stall=self.unfit_stalls(59))
        self.assertFalse(void)
        self.assertIn("rx_gaps, rx_holes, rx_loss", why)

    def test_stalls_before_the_baseline_or_after_the_window_make_no_runner_unfit(self):
        base = sv.baseline_ms(self.unfit["soak"], WINDOWS["unfit"][0])
        end = WINDOWS["unfit"][1]
        self.assertEqual((sv.day_of(base), sv.day_of(end)), (1798070400000,) * 2)
        early = [f"00:55:11.{i:03d}000 stall 9.00 ms" for i in range(100)]
        late = [f"01:05:40.{i:03d}000 stall 9.00 ms" for i in range(100)]
        void, why = judge(self.unfit, "unfit", stall=[*early, *self.unfit_stalls(59), *late])
        self.assertFalse(void)
        self.assertIn("rx_gaps, rx_holes, rx_loss", why)

    def test_an_unfit_runner_excuses_no_crash_and_no_other_failure(self):
        void, why = judge(self.unfit, "unfit", test_rc=139)
        self.assertFalse(void)
        void, why = judge(self.unfit, "unfit", soak=with_fails(self.unfit["soak"], ["FAIL: no status line after the window"]))
        self.assertFalse(void)
        self.assertIn("a failure that is not a counter rise", why)

    def test_an_unfit_runner_excuses_no_dropout_that_did_not_end(self):
        # the peer counts a break when it starts and logs it when the tone returns: 7 rises, 6 lines
        void, why = judge(self.unfit, "unfit", soak=rise(self.unfit["soak"], "tone_gaps", 0, 7))
        self.assertFalse(void)
        self.assertIn("tone_gaps rose 7, the peer logged 6 channel tone break line(s)", why)

    def test_an_unfit_runner_excuses_no_more_lost_sound_than_it_stalled(self):
        # it stalled for 2704.2 ms in all: 259 605 samples, 2028.2 blocks
        for name, most in (("rx_holes", 259_605), ("underruns", 2028)):
            void, why = judge(self.unfit, "unfit", soak=rise(self.unfit["soak"], name, 0, most))
            self.assertTrue(void, why)
            void, why = judge(self.unfit, "unfit", soak=rise(self.unfit["soak"], name, 0, most + 1))
            self.assertFalse(void, name)
            self.assertIn(f"{name} rose {most + 1}, more sound than the runner stalled for", why)
        soak = rise(rise(self.unfit["soak"], "rx_gaps", 0, 1000), "rx_loss", 0, 259_606)
        void, why = judge(self.unfit, "unfit", soak=soak)
        self.assertFalse(void)
        self.assertIn("rx_loss rose 259606, more sound than the runner stalled for", why)

    def test_an_unfit_runner_excuses_no_long_rx_outage(self):
        # 2 gaps: 100 ms each at most
        void, why = judge(self.unfit, "unfit", soak=rise(self.unfit["soak"], "rx_loss", 0, 19_200))
        self.assertTrue(void, why)
        void, why = judge(self.unfit, "unfit", soak=rise(self.unfit["soak"], "rx_loss", 0, 19_201))
        self.assertFalse(void)
        self.assertIn("rx_loss rose 19201 in 2 gap(s), more than 100 ms each", why)

    def test_an_unfit_runner_excuses_no_steady_tx_breaks(self):
        # both channels log a break: 2 x 2704.2 ms at most, the window's own 6 breaks among them
        def with_breaks(n):
            peer = self.unfit["peer"] + [self.brk(f"2026-12-24T01:0{i // 60}:{i % 60:02d}.000000", 90.0) for i in range(n)]
            return judge(self.unfit, "unfit", peer=peer, soak=rise(self.unfit["soak"], "tone_gaps", 0, 6 + n))

        void, why = with_breaks(50)
        self.assertTrue(void, why)
        void, why = with_breaks(61)
        self.assertFalse(void)
        self.assertIn("ms of tone breaks on two channels, more than the runner stalled for", why)

    def test_an_unfit_runner_excuses_no_more_tx_resyncs_than_stalls(self):
        for most, ok in ((900, True), (901, False)):
            soak = with_fails(self.unfit["soak"], [f"FAIL: soak: tx_resyncs= did not rise (0 then {most})"])
            void, why = judge(self.unfit, "unfit", soak=soak)
            self.assertEqual(void, ok, why)
        self.assertIn("tx_resyncs rose 901, the runner stalled 900 times", why)

    def test_an_unfit_runner_excuses_no_counter_a_stall_does_not_raise(self):
        for name in ("play_at_steps", "stamp_jumps", "gaps_unfilled", "tx_recentres", "tx_underruns", "rx_resend_recovered"):
            soak = with_fails(self.unfit["soak"], [f"FAIL: soak: {name}= did not rise (0 then 1)"])
            void, why = judge(self.unfit, "unfit", soak=soak)
            self.assertFalse(void, name)
            self.assertIn(f"risen counters a runner stall does not explain: {name}", why)

    def test_an_unfit_runner_excuses_no_long_dropout(self):
        peer = self.unfit["peer"] + [self.brk("2026-12-24T01:00:00.000000", 2000.0)]
        void, why = judge(self.unfit, "unfit", peer=peer)
        self.assertFalse(void)
        self.assertIn("2000.00 ms, longer than a runner stall explains", why)

    def test_nothing_rose_is_no_void(self):
        void, why = judge(self.tag, "tag", soak=with_fails(self.tag["soak"], drop_fails=True))
        self.assertFalse(void)
        self.assertEqual(why, "nothing rose: not a failed window")

    def test_a_read_error_is_exit_2_never_void(self):
        with tempfile.TemporaryDirectory() as d:
            rc = sv.main(
                [
                    "--obs-log", os.path.join(d, "missing.log"),
                    "--peer-log", os.path.join(d, "missing.log"),
                    "--peer-status", os.path.join(d, "missing.log"),
                    "--stall-log", os.path.join(d, "missing.log"),
                    "--from-ms", "0", "--to-ms", "1", "--test-rc", "1",
                ]
            )
        self.assertEqual(rc, 2)


if __name__ == "__main__":
    unittest.main()
