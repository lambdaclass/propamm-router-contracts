#!/usr/bin/env python3
"""Mutation tests for the Halmos checks: break the router on purpose, and
make sure the check that is supposed to catch the bug does.

A proof that still passes on broken code proves nothing. Each mutant below is
one small, deliberate bug plus the check expected to catch it. For each one
this script:

  1. copies the repo into a temporary directory (the checkout is never
     touched; `lib/` is symlinked, not copied);
  2. applies the bug as exact text replacements, each of which must match
     exactly once, so a mutant can never silently fail to apply;
  3. runs that one check with `--early-exit`;
  4. reports CAUGHT (a counterexample), MISSED (the check still passes) or
     INCONCLUSIVE (timeout, error, or a failure without a counterexample).

Usage (from the repo root; needs Halmos on PATH):

    python3 formal_verification/mutants.py               # everything (~1-2 h)
    python3 formal_verification/mutants.py planner gather   # only these groups
    python3 formal_verification/mutants.py sort-reversed    # one mutant, by name
    python3 formal_verification/mutants.py --list
    python3 formal_verification/mutants.py -j 2          # parallel runs (default 4)

Exits non-zero unless every mutant has its expected outcome. Standard library
only.
"""

import argparse
import os
import re
import shutil
import subprocess
import sys
import tempfile
import time
from concurrent.futures import ThreadPoolExecutor
from dataclasses import dataclass, field

ROUTER = "src/PropAMMRouter.sol"
PLANNER = "src/libraries/SplitPlanner.sol"
UNIV3 = "src/libraries/UniV3Router.sol"
FEES = "src/libraries/FrontendFees.sol"


@dataclass
class Mutant:
    name: str
    group: str
    what: str  # the bug, in words
    file: str
    edits: list  # [(old, new)], applied in order, each old must match once
    check: str  # --function regex
    contract: str = ""  # --contract, when the function name is ambiguous
    expect: str = "caught"  # or "survives": not a bug, kept as documentation
    timeout: int = 3600  # seconds
    extra: list = field(default_factory=list)


GATE = "if (cands[i].out * refSize <= refOut * cands[i].fill) {"
LEG = "uint256 leg = cands[i].fill >= remaining ? remaining : cands[i].fill;"

MUTANTS = [
    # --- No-regret, end to end (SplitNoRegret.t.sol) ---------------------
    Mutant("nr-gate-removed", "noregret", "_waterfall price gate removed",
           ROUTER, [(GATE, "if (false) {")],
           "check_noRegretCertificate_oneVenue"),
    Mutant("nr-gate-removed-fillable", "noregret", "_waterfall price gate removed (fillable path)",
           ROUTER, [(GATE, "if (false) {")],
           "check_noRegretCertificate_oneFillableVenue"),
    Mutant("nr-refine-oversized", "noregret", "reference refined at twice the remaining input",
           ROUTER, [("""uint256 newOut = _tryQuote(fb, tokenIn_, tokenOut_, remaining);
                if (newOut != 0 && newOut <= type(uint128).max) {
                    refSize = remaining;""",
                     """uint256 newOut = _tryQuote(fb, tokenIn_, tokenOut_, remaining * 2);
                if (newOut != 0 && newOut <= type(uint128).max) {
                    refSize = remaining * 2;""")],
           "check_noRegretCertificate_oneVenue"),
    Mutant("nr-minout-off-by-one", "noregret", "full-leg minOut is one below the quote",
           PLANNER, [("if (leg == fill) return out;", "if (leg == fill) return out == 0 ? 0 : out - 1;")],
           "check_noRegretCertificate_oneVenue"),

    # --- Custody (SplitCustody.t.sol) -------------------------------------
    Mutant("custody-venue-allowance", "custody", "router approves each venue for 1 wei before its swap",
           ROUTER, [("IPropAMM(venue).swap(tokenIn, tokenOut, amountIn, amountOutMin, recipient, deadline);",
                     "IERC20(tokenIn).forceApprove(venue, 1); "
                     "IPropAMM(venue).swap(tokenIn, tokenOut, amountIn, amountOutMin, recipient, deadline);")],
           "check_custody_oneFillableVenue"),
    Mutant("custody-fallback-short", "custody", "router keeps 1 wei of the Uniswap leg's input",
           ROUTER, [("""fbAmount += legs[i].amountIn;
            }
        }""", """fbAmount += legs[i].amountIn;
            }
        }
        if (fbAmount > 1) fbAmount -= 1;""")],
           "check_custody_oneFillableVenue"),
    Mutant("custody-no-final-min", "custody", "final delivered >= amountOutMin check removed",
           ROUTER, [("""require(delivered >= r.amountOutMin, InsufficientOutput(r.amountOutMin, delivered));

        if (r.tokenOut == ETH_SENTINEL) {""", "if (r.tokenOut == ETH_SENTINEL) {")],
           "check_custody_oneFillableVenue"),
    Mutant("custody-uni-overapprove-noreset", "custody",
           "Uniswap approved for amountIn + 1 and the approval never reset",
           UNIV3, [("""IERC20(tokenIn).forceApprove(address(swapRouter), amountIn);

        amountOut = IV3SwapRouter(swapRouter)
            .exactInputSingle(""", """IERC20(tokenIn).forceApprove(address(swapRouter), amountIn + 1);

        amountOut = IV3SwapRouter(swapRouter)
            .exactInputSingle("""),
                   ("""        // Prevent later transfers if token was partially pulled
        IERC20(tokenIn).forceApprove(swapRouter, 0);""", "")],
           "check_custody_oneFillableVenue"),
    Mutant("custody-uni-overapprove", "custody",
           "Uniswap approved for amountIn + 1, reset kept: NOT a bug, the reset clears it",
           UNIV3, [("""IERC20(tokenIn).forceApprove(address(swapRouter), amountIn);

        amountOut = IV3SwapRouter(swapRouter)
            .exactInputSingle(""", """IERC20(tokenIn).forceApprove(address(swapRouter), amountIn + 1);

        amountOut = IV3SwapRouter(swapRouter)
            .exactInputSingle(""")],
           "check_custody_oneFillableVenue", expect="survives"),
    Mutant("custody-fee-bps-plus-one", "custody", "frontend fee computed at bps + 1",
           FEES, [("_feeAmount(delivered, fee.bps)", "_feeAmount(delivered, fee.bps + 1)")],
           r"check_custody_fee\(", "SplitCustodyHalmos"),
    Mutant("custody-fee-recipient-short", "custody", "recipient paid 1 wei less than the net",
           FEES, [("IERC20(tokenOut).safeTransfer(recipient, net);",
                   "IERC20(tokenOut).safeTransfer(recipient, net - 1);")],
           r"check_custody_fee\(", "SplitCustodyHalmos"),
    Mutant("custody-fee-zero-leak", "custody",
           "with a zero fee, 1 wei of the output goes to another address (only K2's delivery check sees it)",
           FEES, [("""            if (net > 0) {
                IERC20(tokenOut).safeTransfer(recipient, net);""",
                   """            if (feeAmt == 0 && net > 1) {
                IERC20(tokenOut).safeTransfer(address(0xdEaD), 1);
                net -= 1;
            }
            if (net > 0) {
                IERC20(tokenOut).safeTransfer(recipient, net);""")],
           r"check_custody_fee\(", "SplitCustodyHalmos"),
    Mutant("custody-ethout-unwrap-short", "custody", "router unwraps 1 wei less ETH than delivered",
           ROUTER, [("IWETH(WETH).withdraw(amount);", "IWETH(WETH).withdraw(amount - 1);")],
           r"check_custody_ethOut\(", "SplitCustodyHalmos"),

    # --- Planner (SplitPlanner.t.sol) -------------------------------------
    Mutant("planner-gate-removed", "planner", "_waterfall price gate removed",
           ROUTER, [(GATE + "\n                if (refined) break;", "if (false) {\n                if (refined) break;")],
           r"check_waterfall_gate_2\(", "SplitPlannerHalmos"),
    Mutant("planner-recheck-removed", "planner", "re-check after refining the reference removed",
           ROUTER, [("if (cands[i].out * refSize <= refOut * cands[i].fill) break;", "")],
           r"check_waterfall_gate_2\(", "SplitPlannerHalmos"),
    Mutant("planner-leg-unclamped", "planner", "leg not clamped to the remaining input",
           ROUTER, [(LEG, "uint256 leg = cands[i].fill;"),
                    ("remaining -= leg;", "remaining = remaining > leg ? remaining - leg : 0;")],
           r"check_waterfall_shape_2\(", "SplitPlannerHalmos"),
    Mutant("planner-cap-off-by-one", "planner", "leg cap legCount <= MAX_LEGS",
           ROUTER, [("remaining > 0 && legCount < MAX_LEGS;", "remaining > 0 && legCount <= MAX_LEGS;")],
           r"check_waterfall_shape_6\(", "SplitPlannerHalmos"),
    Mutant("planner-partial-not-last", "planner", "a covering candidate takes half and the loop goes on",
           ROUTER, [(LEG, "uint256 leg = cands[i].fill >= remaining ? (remaining + 1) / 2 : cands[i].fill;")],
           r"check_waterfall_shape_2\(", "SplitPlannerHalmos"),
    Mutant("planner-minout-full-quote", "planner", "minOut is the full quote even for a partial leg",
           ROUTER, [("minOut: SplitPlanner.proRataMin(cands[i].out, cands[i].fill, leg)", "minOut: cands[i].out")],
           r"check_waterfall_shape_2\(", "SplitPlannerHalmos"),
    Mutant("sort-reversed", "planner", "sort comparator reversed",
           PLANNER, [("return lhs > rhs;", "return lhs < rhs;")],
           r"check_sort_3\(", "SplitPlannerHalmos"),
    Mutant("sort-tiebreak-flipped", "planner", "sort tie-break reversed",
           PLANNER, [("return a.fill > b.fill;", "return a.fill < b.fill;")],
           r"check_sort_3\(", "SplitPlannerHalmos"),
    Mutant("sort-drops", "planner", "sort loses an element (key moved to the front not written)",
           PLANNER, [("c[j] = key;", "if (j > 0) c[j] = key;")],
           r"check_sort_3\(", "SplitPlannerHalmos"),

    # --- Execution (SplitExecution.t.sol) ---------------------------------
    Mutant("exec-failed-leg-dropped", "execution", "a failed leg's input is not sent to Uniswap",
           ROUTER, [("""} catch {
                fbAmount += legs[i].amountIn;
            }""", "} catch {}")],
           r"check_execute_2\(", "SplitExecutionHalmos"),
    Mutant("exec-leg-floor-removed", "execution", "per-leg minOut check removed from _dispatchVenue",
           ROUTER, [("""amountOut = IERC20(tokenOut).balanceOf(recipient) - prevTokenOutBalance;
        require(amountOut >= amountOutMin, InsufficientOutput(amountOutMin, amountOut));""",
                     "amountOut = IERC20(tokenOut).balanceOf(recipient) - prevTokenOutBalance;")],
           r"check_execute_2\(", "SplitExecutionHalmos"),
    Mutant("exec-uni-out-uncounted", "execution", "Uniswap's output not added to amountOut",
           ROUTER, [("delivered += fbOut;", "")],
           r"check_execute_2\(", "SplitExecutionHalmos"),
    Mutant("exec-uni-swaps-half", "execution", "Uniswap swaps only half of the remainder",
           ROUTER, [("fbAmount, uniMin, recipient_, fb", "fbAmount - fbAmount / 2, uniMin, recipient_, fb")],
           r"check_execute_2\(", "SplitExecutionHalmos"),

    # --- Candidates (SplitGather.t.sol) -----------------------------------
    Mutant("gather-dedupe-removed", "gather", "duplicate venues not skipped",
           ROUTER, [("if (dup) continue;", "")],
           "check_gather_anyVenueSet", "SplitGatherHalmos"),
    Mutant("gather-whitelist-removed", "gather", "whitelist check in _probeVenue removed",
           ROUTER, [("        if (!_isVenue(venue)) return (0, 0);\n", "")],
           "check_gather_anyVenueSet", "SplitGatherHalmos"),
    Mutant("gather-fallback-not-skipped", "gather", "the fallback not skipped",
           ROUTER, [("if (venueSet[i] == fallbackSwapRouter) continue;", "")],
           "check_gather_anyVenueSet", "SplitGatherHalmos"),
    Mutant("gather-out-bound-removed", "gather", "out <= uint128.max filter removed",
           ROUTER, [("if (fill == 0 || out == 0 || out > type(uint128).max) continue;",
                     "if (fill == 0 || out == 0) continue;")],
           r"check_gather_fillable_1\(", "SplitGatherHalmos"),
    Mutant("gather-overreport-clamped", "gather", "over-reporting quoteFillable clamped instead of discarded",
           ROUTER, [("if (fillable > amountIn) return (0, 0);",
                     "if (fillable > amountIn) return (amountIn, amountOut_);")],
           r"check_gather_fillable_1\(", "SplitGatherHalmos"),
    Mutant("gather-walkdown-misreports", "gather", "saturation walk-down reports twice the size it quoted",
           ROUTER, [("if (outAt < ceiling) return (size, outAt);", "if (outAt < ceiling) return (size * 2, outAt);")],
           r"check_gather_blind_1\(", "SplitGatherHalmos"),
]

COPY_IGNORE = shutil.ignore_patterns(
    ".git", "lib", "out", "out-halmos", "cache", "cache-halmos", "sdk", "node_modules"
)
ANSI = re.compile(r"\x1b\[[0-9;]*m")


def repo_root():
    return os.path.dirname(os.path.dirname(os.path.abspath(__file__)))


def apply(tree, m):
    path = os.path.join(tree, m.file)
    with open(path) as f:
        s = f.read()
    for old, new in m.edits:
        n = s.count(old)
        if n != 1:
            raise ValueError(f"{m.name}: expected 1 match in {m.file}, found {n}:\n{old}")
        s = s.replace(old, new)
    with open(path, "w") as f:
        f.write(s)


def run(m, root, keep):
    start = time.time()
    tree = tempfile.mkdtemp(prefix=f"mutant-{m.name}-")
    try:
        shutil.copytree(root, tree, ignore=COPY_IGNORE, dirs_exist_ok=True)
        os.symlink(os.path.join(root, "lib"), os.path.join(tree, "lib"))
        try:
            apply(tree, m)
        except ValueError as e:
            return m, "inconclusive", str(e), time.time() - start
        cmd = ["halmos", "--function", m.check, "--early-exit", *m.extra]
        if m.contract:
            cmd += ["--contract", m.contract]
        # Some checks pick bitwuzla (`@custom:halmos`); Halmos downloads it on
        # first use and verifies the pinned release's sha256.
        env = dict(os.environ, FOUNDRY_PROFILE="halmos", HALMOS_ALLOW_DOWNLOAD="1")
        try:
            p = subprocess.run(cmd, cwd=tree, env=env, capture_output=True, text=True, timeout=m.timeout)
            out = ANSI.sub("", p.stdout + p.stderr)
        except subprocess.TimeoutExpired:
            return m, "inconclusive", f"timed out after {m.timeout}s", time.time() - start
        with open(os.path.join(tree, "halmos.log"), "w") as f:
            f.write(out)
        if re.search(r"^Counterexample", out, re.M) and "[FAIL]" in out:
            outcome, detail = "caught", "counterexample"
        elif "[PASS]" in out and "[FAIL]" not in out and "[TIMEOUT]" not in out and "[ERROR]" not in out:
            outcome, detail = "survives", "check still passes"
        else:
            tag = re.search(r"\[(FAIL|TIMEOUT|ERROR)\]", out)
            outcome, detail = "inconclusive", (tag.group(0) if tag else "no result") + " without a counterexample"
        if keep:
            detail += f" (tree: {tree})"
        return m, outcome, detail, time.time() - start
    finally:
        if not keep:
            shutil.rmtree(tree, ignore_errors=True)


def main():
    ap = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    ap.add_argument("select", nargs="*", help="mutant names or groups (default: all)")
    ap.add_argument("-j", "--jobs", type=int, default=4)
    ap.add_argument("--list", action="store_true")
    ap.add_argument("--keep", action="store_true", help="keep the mutated trees and Halmos logs")
    args = ap.parse_args()

    chosen = [m for m in MUTANTS if not args.select or m.name in args.select or m.group in args.select]
    unknown = set(args.select) - {m.name for m in MUTANTS} - {m.group for m in MUTANTS}
    if unknown:
        sys.exit(f"unknown mutant or group: {', '.join(sorted(unknown))}")
    if args.list:
        for m in chosen:
            print(f"{m.group:10} {m.name:34} {m.check:42} {m.what}")
        return
    if shutil.which("halmos") is None:
        sys.exit("halmos not found on PATH (uv tool install halmos==0.3.3)")

    root = repo_root()
    print(f"{len(chosen)} mutant(s), {args.jobs} at a time", flush=True)
    bad = 0
    with ThreadPoolExecutor(max_workers=args.jobs) as pool:
        for m, outcome, detail, secs in pool.map(lambda m: run(m, root, args.keep), chosen):
            ok = outcome == m.expect
            bad += not ok
            mark = "ok  " if ok else "BAD "
            print(f"{mark} {outcome.upper():12} {m.name:34} {secs:6.0f}s  {detail}", flush=True)
    print(f"\n{len(chosen) - bad}/{len(chosen)} mutants had the expected outcome")
    sys.exit(1 if bad else 0)


if __name__ == "__main__":
    main()
