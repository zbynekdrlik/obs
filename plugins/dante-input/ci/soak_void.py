#!/usr/bin/env python3
"""Whether a failed soak window is VOID: a runner stall, not obs or dlink (obs#114).

A GitHub runner is a shared VM: now and then the host does not run it for several ms. The
soak's pumps (ours, obs-ci, and the test peer's, ci-peer) then wake late; one more than its
margin W late re-bootstraps and the counters rise. Until obs#114 any rise failed the whole job
and a person reran it (most releases since 19.11, obs#1). This is dstack's CI peer gate
(tools/linux/tests/ci_peer_gate.py, dstack #305/#339/#370) on the soak's own evidence, with
stricter accounting for obs's counters:

An unfit runner judges nothing (obs#202): with at least 60 stalls of 6 ms or more seen by the
witness in the window (one every 10 s; the noisiest window the rules below could judge had 16) the
window is VOID when 0 holds, every failed check is a rise of a counter a stall can raise
(UNFIT_EXPLAINED), every tone break ended within 100 ms, `rx_loss` is at most 100 ms a gap,
`tx_resyncs` at most the stalls, and each of `rx_loss`, `rx_holes`, `underruns` and a channel's tone
breaks at most the time the runner stalled for in all. VOID never passes a window, it only
measures again, and three in a row fail the job.

On any other runner a window whose checks failed is VOID only when ALL of these hold:
0. the module test exited 1 (failed checks) and printed its summary `soak: N failure(s)` with N
   its FAIL lines: a crash, a signal or a hang is never void;
1. every failed check is a counter that did not stay flat (`FAIL: soak: ... did not rise (A then B)`);
   any other failure (a missing line, a dead device, a tone level) stands, and so does a risen
   counter a re-bootstrap does not explain: only `underruns`, `own_skips`, `tone_gaps` and
   `tx_resyncs` may rise (bounded in 5 and 6);
2. at least one pump re-bootstrapped in the window, ours or the peer's, or ours woke later than
   its margin W and within `rx_margin` (obs#210, dlink v1.0.7: it loses our output only, with no
   re-bootstrap). Such a wake needs the evidence of 3 for itself, and explains a break as in 6;
3. every re-bootstrap of ours (dlink's pump watch line in the soak log, once a second) was caused
   by a late wake and has runner evidence: the stall witness (a third process with no Dante code)
   saw a stall in that second, or the line counts that one re-bootstrap alone and its sleep
   returned past the margin and within 500 us of the wake's whole lateness (`oversleep_max_us`
   vs `behind_max_us`: the thread was not run when its timer fired; dstack #339). Several in one
   second count when each one's own late-wake line says so (`oversleep_us`, obs#199). Thread CPU
   against wall is no evidence on these VMs (host steal counts as CPU, dstack#354);
4. every re-bootstrap of the peer's (its status: `engine.rebootstraps`, `rebootstraps_late` and
   `late_wakes_recent` with each wake's own `oversleep_us`, unioned over the window's statuses)
   was a late wake whose own sleep returned at least half its lateness late (the peer runs dlink
   too: a witness overlap alone is a coincidence on a noisy runner), with the same evidence;
5. `underruns` rose by exactly the blocks those re-bootstraps lost (the watch lines' `missed`),
   the peer's `own_skips` by at most its re-bootstraps, and `tx_resyncs` by at most the restarts of
   our TX schedule whose own sleep returned that late (obs#199);
6. no pump second of ours is judged OURS, UNPROVEN, UNMEASURED or UNCLASSIFIED (soak_verdict.py's
   rules); `tone_gaps` rose by at most the breaks the peer logged, and each break starts beside a
   re-bootstrap (ours or the peer's, -50..+250 ms), or, a 2-sample `misplaced` one, the peer's own
   pump skip, or, a silence right at the end of a stall of 4 ms or more (-2..+5 ms, obs#199): a
   packet has about 4 ms left on its way to the peer, less than the margin, so the silence is at
   most the stall less those 4 ms. Any other late wake within the margin is no evidence for a break.
The window starts at the module test's baseline (obs#180), not where OBS was started: a window
after a void one begins with the silence of OBS's own restart, which the counters do not hold.
Any doubt is "the rise stands" (exit 1). The window's evidence is kept either way.

Usage: soak_void.py --obs-log soak-N.log --peer-log peer.log --peer-status peer-status.log
                    --stall-log stall.log --from-ms A --to-ms B --test-rc RC
Exit 0 VOID, 1 the rise stands, 2 a usage or read error; the reason on stdout.
"""

import argparse
import datetime
import json
import os
import re
import sys

# run with `python3 -I` (CI): the script's own dir is not on the path then
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import soak_verdict as sv  # noqa: E402

# both scripts judge the run from the module test's baseline (obs#180)
baseline_ms = sv.baseline_ms

RATE_HZ = sv.RATE_HZ
BLOCK = 128  # samples in one pump block
# How far the sleep's oversleep may fall short of the wake's whole lateness, us (dstack #339).
OVERSLEEP_SLACK_US = 500
# A watch line is logged at the end of its second; the stall it reports lies in the 2 s before.
WATCH_SPAN_MS = 2000
# How far before the window's first status a peer re-bootstrap may lie (the status is rewritten
# once a second), and how long after a peer wake its own watch line may come, ms.
STATUS_AGE_MS = 1500
WATCH_AFTER_MS = 2000
# Slack between a pump's and the witness's stall intervals, ms.
SLACK_MS = 2
# The longest tone break a runner re-bootstrap explains, ms: it loses at most ~10 blocks (13 ms at
# 128 frames / 96 kHz) and the peer hears up to one OBS audio tick of silence around it (~24 ms,
# obs#56); a longer break is a dropout of its own.
RUNNER_BREAK_MAX_MS = 100
# obs#199: the shortest stall that can make a packet miss its play time at the peer, ms (the Dante
# latency of 8.36 ms less the 4.3 ms a packet takes on a quiet run), and where, from the stall's
# end, the silence of those packets starts. Narrow on purpose: chance must not fill it.
LATE_PACKET_STALL_MS = 4.0
# obs#202: a runner with this many witnessed stalls as long as the pump's margin in one window is
# unfit to judge it.
UNFIT_STALL_MS = 6.0
UNFIT_STALLS = 60
PEER_CHANNELS = 2  # the peer's RX channels, each logs its own tone breaks
# The counters stalls in both pumps and both TX threads can raise there; any other stands.
UNFIT_EXPLAINED = ("underruns", "own_skips", "tone_gaps", "tx_resyncs", "rx_loss", "rx_gaps", "rx_holes")
SILENCE_BEFORE_MS = 2
SILENCE_AFTER_MS = 5
# our TX thread's schedule restart (dlink): frames late, its limit, its own sleep's lateness
TX_RESTART = re.compile(
    r"(\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}\.\d{3})Z .*the TX schedule starts again .*?"
    r"\blag=(\d+) max_lag=(\d+) oversleep_us=(\d+)"
)
TX_RESTART_APART_MS = 1000
TX_RESYNCS = re.compile(r"(\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}\.\d{3})Z dante-input status: .*?\btx_resyncs=(\d+)")

SUMMARY = re.compile(r"^soak: (\d+) failure\(s\)")
# The counters a runner re-bootstrap may raise, each bounded below in judge(): our pump's lost
# blocks, the peer's own skips and the tone gaps it heard (every break judged RUNNER/PEER).
# `tx_resyncs` only by resyncs_explained(). Any other risen counter (holes, loss, stamp jumps, ...)
# stands.
EXPLAINED = ("underruns", "own_skips", "tone_gaps")
RISE = re.compile(r"^FAIL: soak: (?:the peer's )?([a-z_]+)=? did not rise \((\d+) then (\d+)")
FAIL = re.compile(r"^FAIL: ")
PEER_STATUS = re.compile(r"^(\d{2}):(\d{2}):(\d{2})\.(\d+) (\{.*\})\s*$")


def day_of(ms):
    """UTC midnight of `ms`, ms."""
    d = datetime.datetime.fromtimestamp(ms / 1000, tz=datetime.timezone.utc)
    return int(datetime.datetime(d.year, d.month, d.day, tzinfo=datetime.timezone.utc).timestamp() * 1000)


def failures(obs_lines):
    """(risen counters {name: (before, after)}, other failure lines). The module test must have
    ended with its summary (`soak: N failure(s)`, N the FAIL lines): a crash or a hang has none."""
    risen, other = {}, []
    fails = sum(1 for line in obs_lines if FAIL.match(line))
    summary = [int(m.group(1)) for line in obs_lines for m in [SUMMARY.match(line)] if m]
    if summary != [fails]:
        other.append(f"the module test's summary reads {summary}, {fails} FAIL line(s): it did not end normally")
    for line in obs_lines:
        if not FAIL.match(line):
            continue
        m = RISE.match(line)
        if m and int(m.group(3)) > int(m.group(2)):
            risen[m.group(1)] = (int(m.group(2)), int(m.group(3)))
        else:
            other.append(line.strip())
    return risen, other


def witnessed(start_ms, end_ms, seen):
    """[start_ms, end_ms] overlaps a witness stall (start, end), within SLACK_MS."""
    return any(s - SLACK_MS <= end_ms and start_ms <= e + SLACK_MS for s, e in seen)


def after_midnight(at_ms, from_ms):
    """A time-of-day read on the window's first day: past UTC midnight when it lands over 12 h
    before the window's start, before that midnight when over 12 h after it."""
    if at_ms < from_ms - 43_200_000:
        return at_ms + 86_400_000
    return at_ms - 86_400_000 if at_ms > from_ms + 43_200_000 else at_ms


def stall_intervals(stall_lines, day_ms, from_ms):
    """The witness's stalls as (start_ms, end_ms): a line is the wake after the stall."""
    out = []
    for at, ms in sv.stalls(stall_lines, day_ms):
        at = after_midnight(at, from_ms)
        out.append((at - ms, at))
    return out


def tone_breaks(peer_lines, from_ms, to_ms):
    """The peer's tone breaks in the window: (at_ms, ms, kind), one per channel (tone_gaps sums the
    peer's RX channels): judged one by one, never merged, so a long break on one channel is not
    hidden behind the other's short one."""
    return [
        (sv.utc_ms(m.group(1)), float(m.group(3)), m.group(4))
        for line in peer_lines
        for m in [sv.BREAK.search(line)]
        if m and from_ms <= sv.utc_ms(m.group(1)) <= to_ms
    ]


def our_watch(obs_lines, from_ms, to_ms):
    """Our pump watch lines in the window: (at_ms, fields), fields as soak_verdict reads them."""
    return [
        (f["_ms"], f)
        for f in sv.pump_seconds(obs_lines)
        if f.get("_ms") is not None and from_ms <= f["_ms"] <= to_ms + WATCH_SPAN_MS
    ]


def evidenced(behind_us, oversleep_us, margin, alone):
    """A late wake's own sleep returned past the margin and about the whole lateness."""
    return (
        alone
        and behind_us is not None
        and oversleep_us is not None
        and margin is not None
        and oversleep_us * RATE_HZ > margin * 1_000_000
        and oversleep_us >= behind_us - OVERSLEEP_SLACK_US
    )


def tx_restarts(obs_lines, from_ms, to_ms):
    """Our TX schedule's restarts in the window that its own late sleep explains, as (UTC ms,
    reason). Each flow slot logs its own line: restarts within a second are one stall."""
    out = []
    for line in obs_lines:
        m = TX_RESTART.search(line)
        if not m or not from_ms <= sv.utc_ms(m.group(1)) <= to_ms:
            continue
        at = sv.utc_ms(m.group(1))
        lag, limit, over = (int(m.group(i)) for i in (2, 3, 4))
        if evidenced(lag * 1_000_000 // RATE_HZ, over, limit, alone=True) and all(
            abs(at - seen) >= TX_RESTART_APART_MS for seen, _ in out
        ):
            out.append(
                (at, f"our TX schedule restart at {at}: {lag} frames late, its sleep returned {over} us late")
            )
    return out


def resyncs_explained(obs_lines, rose, from_ms, to_ms):
    """The restarts that explain a rise of `tx_resyncs` by `rose`, or None. Each step of the counter
    between two of our status lines needs as many restarts between those lines."""
    steps, used, last = 0, [], None
    restarts = tx_restarts(obs_lines, from_ms, to_ms)
    for line in obs_lines:
        m = TX_RESYNCS.search(line)
        if not m or sv.utc_ms(m.group(1)) > to_ms:
            continue
        at, count = sv.utc_ms(m.group(1)), int(m.group(2))
        if last is not None and at > from_ms and count > last[1]:
            here = [why for t, why in restarts if last[0] < t <= at]
            if count - last[1] > len(here):
                return None
            steps += count - last[1]
            used += here
        last = (at, count)
    return used if steps == rose else None


def late_packet_stalls(seen, wake_list, sleeps, peer_wake_list):
    """The stalls that can make packets late, as (end_ms, ms): the witness's, and the late wakes of
    our pump and the peer's whose own sleep returned about that late."""
    out = [(e, e - s) for s, e in seen]
    ours = [(w[0], w[1], sleeps.get(w[0])) for w in wake_list]
    peers = [(w["unix_ms"], w["behind_us"], w.get("oversleep_us")) for w in peer_wake_list]
    for at, behind, over in ours + peers:
        if over is not None and over >= behind - OVERSLEEP_SLACK_US:
            out.append((at, behind / 1000))
    return [s for s in out if s[1] >= LATE_PACKET_STALL_MS]


def judge_ours(watch, seen, wake_list=(), peer_held=(), sleeps=None):
    """(re-bootstraps, blocks lost, problems, reasons) of our watch lines. `wake_list` is
    dante-input's own late wakes (UTC ms at the wake, us behind, note): a re-bootstrap is matched
    to its wake by time, and the witness must overlap that wake's own late interval, or the
    peer's pump (another process) was held at the same instant (`peer_held`: its late wakes whose
    own sleep returned that late, as (start_ms, end_ms)). `sleeps` is how late each of those
    wakes' own sleep returned (UTC ms: us), where measured."""
    sleeps = sleeps or {}
    reb = lost = 0
    problems, why = [], []
    used = set()
    for at, f in watch:
        n = sv.num(f, "rebootstraps") or 0
        if n == 0:
            continue
        reb += n
        lost += sv.num(f, "missed") or 0
        cause = f.get("cause", "")
        if "late" not in cause.split("+") or any(c not in ("late", "none") for c in cause.split("+")):
            problems.append(f"ours at {at}: {n} re-bootstrap(s) not caused by a late wake alone (cause={cause})")
            continue
        # this line's re-bootstrapping wakes: logged in the 2 s before it, each matched once
        mine = [
            w
            for w in wake_list
            if at - WATCH_SPAN_MS < w[0] <= at and "re-bootstrapped" in w[2] and w[0] not in used
        ][:n]
        # they are this line's only when the most late of them is the line's `behind_max_us`
        behind, over, margin = (sv.num(f, k) for k in ("behind_max_us", "oversleep_max_us", "margin"))
        listed = len(mine) == n and max(w[1] for w in mine) == behind

        def held(w):
            return witnessed(w[0] - w[1] / 1000, w[0], seen) or witnessed(w[0] - w[1] / 1000, w[0], peer_held)

        if listed and all(held(w) for w in mine):
            used.update(w[0] for w in mine)
            why.append(
                f"ours at {at}: {n} re-bootstrap(s), each wake in a witnessed host stall or with the "
                "peer's pump held at the same instant"
            )
            continue
        if listed and all(evidenced(w[1], sleeps.get(w[0]), margin, alone=True) for w in mine):
            used.update(w[0] for w in mine)
            why.append(f"ours at {at}: {n} re-bootstrap(s), each wake's own sleep returned that late")
            continue
        if evidenced(behind, over, margin, alone=(n == 1 and cause == "late")):
            why.append(f"ours at {at}: {behind} us behind, its sleep returned {over} us late (the scheduler's)")
            continue
        problems.append(
            f"ours at {at}: {n} re-bootstrap(s) ({behind} us behind, oversleep {over} us) with no runner "
            f"evidence ({len(mine)} of its wakes listed)"
        )
    return reb, lost, problems, why


def judge_tx_late(watch, seen, wake_list, peer_held, sleeps):
    """(times of our late wakes that lost our output only, problems, reasons), obs#210: every wake
    past W without a re-bootstrap in the 2 s before a line that says so, each with its own evidence."""
    found, problems, why = [], [], []
    for at, f in watch:
        if not sv.tx_late(f):
            continue
        margin = sv.num(f, "margin")
        mine = [
            w
            for w in wake_list
            if at - WATCH_SPAN_MS < w[0] <= at and "re-bootstrapped" not in w[2] and sv.over_margin(w[1], margin)
        ]
        if not mine and not sv.num(f, "rebootstraps"):
            problems.append(f"ours at {at}: output written late, none of its wakes listed")
        for w in mine:
            if w[0] in found:
                continue
            found.append(w[0])
            over = sleeps.get(w[0])
            start = w[0] - w[1] / 1000
            if witnessed(start, w[0], seen) or witnessed(start, w[0], peer_held):
                why.append(f"ours at {w[0]}: {w[1]} us behind, its output late, in a witnessed host stall")
            elif evidenced(w[1], over, margin, alone=True):
                why.append(f"ours at {w[0]}: {w[1]} us behind, its output late, its sleep returned {over} us late")
            else:
                problems.append(
                    f"ours at {w[0]}: a late wake ({w[1]} us behind, its output late, oversleep {over} us) "
                    "with no runner evidence"
                )
    return found, problems, why


def peer_statuses(status_lines, day_ms, from_ms, to_ms):
    """The peer's status objects in the window, as (at_ms, status), led by the last one before it:
    the window's rises count from there."""
    out, before = [], None
    for line in status_lines:
        m = PEER_STATUS.match(line)
        if not m:
            continue
        h, mi, s = int(m.group(1)), int(m.group(2)), int(m.group(3))
        at = after_midnight(day_ms + ((h * 60 + mi) * 60 + s) * 1000 + int((m.group(4) + "000")[:3]), from_ms)
        if at > to_ms:
            continue
        try:
            st = (at, json.loads(m.group(5)))
        except json.JSONDecodeError:
            continue
        if at >= from_ms:
            out.append(st)
        elif before is None or at > before[0]:
            before = st
    return out if before is None else [before] + out


def peer_watch(peer_lines):
    """The peer's pump watch lines: (at_ms, fields)."""
    out = []
    for line in peer_lines:
        if sv.PUMP_WARNING not in line:
            continue
        at = sv.line_ms(line, sv.PEER_TIME)
        if at is not None:
            out.append((at, dict(sv.FIELD.findall(line.split(sv.PUMP_WARNING, 1)[1]))))
    return out


def peer_wakes(statuses, from_ms, to_ms):
    """The peer's late wakes in the window, the union (by time) over every status: each status
    carries the pump's recent ring, so the union holds a wake the last ring dropped."""
    seen_at = {}
    for _, st in statuses:
        for w in st["device"]["engine"].get("late_wakes_recent", []):
            if from_ms - STATUS_AGE_MS <= w["unix_ms"] <= to_ms:
                seen_at[w["unix_ms"]] = w
    return [seen_at[k] for k in sorted(seen_at)]


def peer_held(statuses, from_ms, to_ms):
    """The peer's late wakes in the window whose own sleep returned about that late (the
    scheduler held its pump), as (start_ms, end_ms)."""
    out = {}
    for _, st in statuses:
        for w in st["device"]["engine"].get("late_wakes_recent", []):
            over = w.get("oversleep_us")
            if over is not None and over >= w["behind_us"] - OVERSLEEP_SLACK_US and from_ms - STATUS_AGE_MS <= w["unix_ms"] <= to_ms:
                out[w["unix_ms"]] = (w["unix_ms"] - w["behind_us"] / 1000, w["unix_ms"])
    return [out[k] for k in sorted(out)]


def judge_peer(statuses, watch, seen, from_ms, to_ms):
    """(re-bootstraps, problems, reasons) of the peer in the window."""
    if len(statuses) < 2:
        return 0, ["the peer's status was not read twice in the window"], []
    first, last = statuses[0][1]["device"]["engine"], statuses[-1][1]["device"]["engine"]
    rise = last["rebootstraps"] - first["rebootstraps"]
    if rise == 0:
        return 0, [], []
    late = last.get("rebootstraps_late", 0) - first.get("rebootstraps_late", 0)
    if late != rise:
        return rise, [f"peer: {rise - late} of {rise} re-bootstraps were not late wakes"], []
    found = [w for w in peer_wakes(statuses, from_ms, to_ms) if w.get("rebootstrap")]
    if len(found) < late:
        return rise, [f"peer: {late} re-bootstraps rose, {len(found)} in its recent late wakes"], []
    problems, why = [], []
    for w in found:
        at, behind = w["unix_ms"], w["behind_us"]
        over = w.get("oversleep_us")
        # the peer runs dlink too: its wake counts only when its own sleep returned at least half
        # the lateness late (the scheduler's), whatever the witness saw (cf. soak_verdict's rule)
        if over is None or over * 2 < behind:
            problems.append(f"peer at {at}: re-bootstrap ({behind} us behind, oversleep {over} us) not the scheduler's")
            continue
        if witnessed(at - behind / 1000, at, seen):
            why.append(f"peer at {at}: re-bootstrap in a witnessed host stall")
            continue
        margin = next(
            (sv.num(f, "margin") for t, f in watch if at < t <= at + WATCH_AFTER_MS and sv.num(f, "margin")),
            None,
        )
        if evidenced(behind, w.get("oversleep_us"), margin, alone=True):
            why.append(f"peer at {at}: {behind} us behind, its sleep returned {w['oversleep_us']} us late")
            continue
        problems.append(f"peer at {at}: re-bootstrap ({behind} us behind) with no runner evidence")
    return rise, problems, why


# A pump second's verdict words that are not runner evidence.
NOT_RUNNER = ("OURS", "UNPROVEN", "UNMEASURED", "UNCLASSIFIED")


def verdict_words(v):
    """A split_verdict line's words: `[HH:MM:SS.mmm ]word; word [facts]` -> [word, word]."""
    head = v.split(" [", 1)[0]
    words = [w.strip() for w in head.split(";")]
    if words and re.match(r"^\d{2}:\d{2}:\d{2}\.\d{3} ", words[0]):
        words[0] = words[0].split(" ", 1)[1]
    return words


def judge_unfit(risen, brks, stalled):
    """(void, reason) for a window on an unfit runner (obs#202), `stalled` its witnessed stalls, ms."""
    problems = []
    other = sorted(k for k in risen if k not in UNFIT_EXPLAINED)
    if other:
        problems.append("risen counters a runner stall does not explain: " + ", ".join(other))
    rose = {k: a - b for k, (b, a) in risen.items()}
    # a break is counted when it starts and logged when it ends: one with no line is still open
    if rose.get("tone_gaps", 0) > len(brks):
        problems.append(f"tone_gaps rose {rose['tone_gaps']}, the peer logged {len(brks)} channel tone break line(s)")
    for at, ms, _ in brks:
        if ms > RUNNER_BREAK_MAX_MS:
            problems.append(f"tone break at {at}: {ms:.2f} ms, longer than a runner stall explains ({RUNNER_BREAK_MAX_MS} ms)")
    for name, samples in (("rx_loss", 1), ("rx_holes", 1), ("underruns", BLOCK)):
        if rose.get(name, 0) * samples * 1000 / RATE_HZ > sum(stalled):
            problems.append(f"{name} rose {rose[name]}, more sound than the runner stalled for ({sum(stalled):.0f} ms)")
    gaps = rose.get("rx_gaps", 0)
    if rose.get("rx_loss", 0) * 1000 / RATE_HZ > gaps * RUNNER_BREAK_MAX_MS:
        problems.append(f"rx_loss rose {rose['rx_loss']} in {gaps} gap(s), more than {RUNNER_BREAK_MAX_MS} ms each")
    broken = sum(ms for _, ms, _ in brks)
    if broken > PEER_CHANNELS * sum(stalled):
        problems.append(
            f"{broken:.0f} ms of tone breaks on two channels, more than the runner stalled for ({sum(stalled):.0f} ms)"
        )
    if rose.get("tx_resyncs", 0) > len(stalled):
        problems.append(f"tx_resyncs rose {rose['tx_resyncs']}, the runner stalled {len(stalled)} times")
    if problems:
        return False, "the rise stands: " + "; ".join(problems)
    listed = ", ".join(f"{k} {b}->{a}" for k, (b, a) in sorted(risen.items()))
    return True, (
        f"VOID ({listed}): the runner was unfit: {sum(ms >= UNFIT_STALL_MS for ms in stalled)} stalls of "
        f"{UNFIT_STALL_MS:.0f} ms or more (limit {UNFIT_STALLS}), the longest {max(stalled):.1f} ms"
    )


def judge(obs_lines, peer_lines, status_lines, stall_lines, from_ms, to_ms, test_rc=1):
    """(void, reason) for one soak window; `test_rc` the module test's exit code (1: failed
    checks; anything else is a crash or a signal, never void)."""
    if test_rc != 1:
        return False, f"the module test exited {test_rc}, not 1 (failed checks): never void"
    risen, other = failures(obs_lines)
    if other:
        return False, "a failure that is not a counter rise: " + " | ".join(other[:3])
    if not risen:
        return False, "nothing rose: not a failed window"
    from_ms = baseline_ms(obs_lines, from_ms)
    day = day_of(from_ms)
    seen = stall_intervals(stall_lines, day, from_ms)
    brks = tone_breaks(peer_lines, from_ms, to_ms)
    stalled = [at - start for start, at in seen if from_ms <= at <= to_ms]
    if sum(ms >= UNFIT_STALL_MS for ms in stalled) >= UNFIT_STALLS:
        return judge_unfit(risen, brks, stalled)
    ours = our_watch(obs_lines, from_ms, to_ms)
    statuses = peer_statuses(status_lines, day, from_ms, to_ms)
    our_wakes, sleeps = sv.wakes(obs_lines), sv.wake_sleeps(obs_lines)
    window_wakes = [w for w in our_wakes if w[0] >= from_ms]
    held = peer_held(statuses, from_ms, to_ms)
    reb, lost, problems, why = judge_ours(ours, seen, window_wakes, held, sleeps)
    tx_late_at, tx_problems, tx_why = judge_tx_late(ours, seen, window_wakes, held, sleeps)
    problems += tx_problems
    why += tx_why
    peer_rise, peer_problems, peer_why = judge_peer(statuses, peer_watch(peer_lines), seen, from_ms, to_ms)
    problems += peer_problems
    why += peer_why
    if reb + peer_rise == 0 and not any(sv.tx_late(f) for _, f in ours):
        return False, "no pump re-bootstrapped: the rise is not a runner stall"
    explained = set(EXPLAINED)
    if "tx_resyncs" in risen:
        restarts = resyncs_explained(obs_lines, risen["tx_resyncs"][1] - risen["tx_resyncs"][0], from_ms, to_ms)
        if restarts is not None:
            explained.add("tx_resyncs")
            why += restarts
    unexplained = sorted(k for k in risen if k not in explained)
    if unexplained:
        problems.append("risen counters a re-bootstrap does not explain: " + ", ".join(unexplained))
    if "underruns" in risen and risen["underruns"][1] - risen["underruns"][0] != lost:
        b, a = risen["underruns"]
        problems.append(f"underruns rose {a - b}, the re-bootstraps lost {lost} blocks")
    if "own_skips" in risen and risen["own_skips"][1] - risen["own_skips"][0] > peer_rise:
        problems.append(f"own_skips rose more than the peer's {peer_rise} re-bootstrap(s)")
    host = [(after_midnight(at, from_ms), ms) for at, ms in sv.stalls(stall_lines, day)]
    for at, f in ours:
        v = sv.split_verdict(f, host)
        if any(w.startswith(NOT_RUNNER) for w in verdict_words(v)):
            problems.append(f"pump second at {at}: {v}")
    # Tone breaks: soak_verdict calls a break RUNNER next to ANY late wake, also one within the
    # margin that lost nothing (17% of a noisy window). Here a break counts only beside a
    # re-bootstrap inside the window (ours, or the peer's, each already required to have runner
    # evidence; one before it is not judged and excuses nothing), or, for a
    # 2-sample `misplaced` one, the peer's own pump skip, or, for a silence, right at the end of a
    # stall long enough to make packets late, for no longer than it can (obs#199); and tone_gaps may rise by at most the
    # breaks the peer logged.
    lines_in = len(brks)
    if "tone_gaps" in risen and risen["tone_gaps"][1] - risen["tone_gaps"][0] > lines_in:
        b, a = risen["tone_gaps"]
        problems.append(f"tone_gaps rose {a - b}, the peer logged {lines_in} channel tone break line(s)")
    reb_at = [w[0] for w in our_wakes if "re-bootstrapped" in w[2] and w[0] >= from_ms]
    reb_at += [w["unix_ms"] for w in peer_wakes(statuses, from_ms, to_ms) if w.get("rebootstrap") and w["unix_ms"] >= from_ms]
    skips = [at for at in sv.peer_skips(peer_lines) if at >= from_ms]
    stalls = late_packet_stalls(seen, our_wakes, sleeps, peer_wakes(statuses, from_ms, to_ms))
    for at, ms, kind in brks:
        start = at - round(ms)
        cut = [s for e, s in stalls if kind == "silence" and ms <= s - LATE_PACKET_STALL_MS and -SILENCE_BEFORE_MS <= start - e <= SILENCE_AFTER_MS]
        if ms > RUNNER_BREAK_MAX_MS:
            problems.append(f"tone break at {at}: {ms:.2f} ms, longer than a re-bootstrap explains ({RUNNER_BREAK_MAX_MS} ms)")
            continue
        if any(-sv.MATCH_BEFORE_MS <= start - t <= sv.MATCH_AFTER_MS for t in reb_at):
            why.append(f"tone break at {at}: beside a re-bootstrap")
        elif any(-sv.MATCH_BEFORE_MS <= start - t <= sv.MATCH_AFTER_MS for t in tx_late_at):
            why.append(f"tone break at {at}: beside a late wake that lost our output")
        elif kind == "misplaced" and any(-sv.PEER_BEFORE_MS <= p - at <= sv.PEER_WATCH_MS for p in skips):
            why.append(f"tone break at {at}: the peer's own pump skip")
        elif cut:
            why.append(f"tone break at {at}: right after a {max(cut):.1f} ms stall")
        else:
            problems.append(f"tone break at {at} ({ms:.2f} ms, {kind}): no re-bootstrap or peer skip beside it")
    if problems:
        return False, "the rise stands: " + "; ".join(problems)
    rose = ", ".join(f"{k} {b}->{a}" for k, (b, a) in sorted(risen.items()))
    return True, f"VOID ({rose}): " + "; ".join(why)


def main(argv):
    p = argparse.ArgumentParser()
    p.add_argument("--obs-log", required=True)
    p.add_argument("--peer-log", required=True)
    p.add_argument("--peer-status", required=True)
    p.add_argument("--stall-log", required=True)
    p.add_argument("--from-ms", type=int, required=True)
    p.add_argument("--to-ms", type=int, required=True)
    p.add_argument("--test-rc", type=int, required=True, help="the module test's exit code")
    a = p.parse_args(argv)
    try:

        def lines(path):
            with open(path, encoding="utf-8", errors="replace") as f:
                return f.read().splitlines()

        is_void, reason = judge(
            lines(a.obs_log), lines(a.peer_log), lines(a.peer_status), lines(a.stall_log), a.from_ms, a.to_ms, a.test_rc
        )
    except Exception as e:  # noqa: BLE001 -- any read error is 2, never "void"
        print(f"soak_void error: {e!r}")
        return 2
    print(reason)
    return 0 if is_void else 1


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
