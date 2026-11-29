"""obs#114: soak_void.py on the real first-attempt evidence of the v0.4.66 release (obs#112).

fixtures/soak_void/main: the main proof's attempt 1 (run 46280758432, job 141402533127), a host
stall: underruns 0->47, own_skips 0->10, 795 witnessed stalls. fixtures/soak_void/tag: the tag
run's attempt 1 (run 46280758086, job 141402600369), a peer stall: own_skips 0->1, our counters
flat. The peer's status is trimmed to its engine's re-bootstrap fields, kept when they change.
"""

import os
import sys
import tempfile
import unittest

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import soak_void as sv  # noqa: E402

HERE = os.path.dirname(os.path.abspath(__file__))
WINDOWS = {"main": (1795968509847, 1795969130338), "tag": (1795968246845, 1795968867331)}


def load(kind):
    d = os.path.join(HERE, "fixtures", "soak_void", kind)

    def lines(name):
        with open(os.path.join(d, name), encoding="utf-8", errors="replace") as f:
            return f.read().splitlines()

    return {n: lines(n + ".log") for n in ("soak", "peer", "peer-status", "stall")}


def judge(ev, kind, **change):
    ev = {**ev, **change}
    a, b = WINDOWS[kind]
    return sv.judge(ev["soak"], ev["peer"], ev["peer-status"], ev["stall"], a, b)


class Void(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.main = load("main")
        cls.tag = load("tag")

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

    def test_underruns_that_the_re_bootstraps_do_not_account_for_stand(self):
        soak = [l.replace("underruns= did not rise (0 then 47)", "underruns= did not rise (0 then 48)") for l in self.main["soak"]]
        void, why = judge(self.main, "main", soak=soak)
        self.assertFalse(void)
        self.assertIn("underruns rose 48, the re-bootstraps lost 47 blocks", why)

    def test_a_failure_that_is_not_a_counter_rise_stands(self):
        void, why = judge(self.main, "main", soak=self.main["soak"] + ["FAIL: no status line after the window"])
        self.assertFalse(void)
        self.assertIn("a failure that is not a counter rise", why)

    def test_a_rise_with_no_re_bootstrap_stands(self):
        soak = [l for l in self.tag["soak"] if "engine pump lost or overran" not in l]
        soak.append("FAIL: soak: rx_holes= did not rise (0 then 3)")
        flat = [self.tag["peer-status"][0], self.tag["peer-status"][0]]
        void, why = judge(self.tag, "tag", soak=soak, **{"peer-status": flat})
        self.assertFalse(void)
        self.assertEqual(why, "no pump re-bootstrapped: the rise is not a runner stall")

    def test_a_peer_re_bootstrap_without_runner_evidence_stands(self):
        # no witness, and the peer's own wake without its sleep's oversleep
        status = [l.replace('"oversleep_us":', '"oversleep_was":') for l in self.tag["peer-status"]]
        void, why = judge(self.tag, "tag", stall=[], **{"peer-status": status})
        self.assertFalse(void)
        self.assertIn("peer at 1795968589675: re-bootstrap (6031 us behind) with no runner evidence", why)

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
        self.assertIn("tone break: OURS", why)

    def test_nothing_rose_is_no_void(self):
        soak = [l for l in self.tag["soak"] if not l.startswith("FAIL: ")]
        void, why = judge(self.tag, "tag", soak=soak)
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
                    "--from-ms", "0", "--to-ms", "1",
                ]
            )
        self.assertEqual(rc, 2)


if __name__ == "__main__":
    unittest.main()
