# Formal verification

Properties of the split / multi-leg path (`swapSplitV1`) proven over the real
router bytecode with [Halmos](https://github.com/a16z/halmos), for **every**
input and every behaviour of the venues, within stated bounds.

## Layout

| Path | What |
|---|---|
| `Split*.t.sol` | the Halmos checks (`check_*` functions) |
| `mocks/` | symbolic venues and Uniswap, and `PlannerHarness` (exposes the router's internal planning and execution code) |
| `no_regret_lemma.py` | the arithmetic half of no-regret (z3) |
| `mutants.py` | mutation tests for the checks |

Two config files stay at the repo root, because that is where the tools look
for them: `halmos.toml` and the `[profile.halmos]` section of `foundry.toml`.
The checks also share `test/mocks/MockERC20.sol` with the regular suite.

## Running

```sh
uv tool install halmos==0.3.3              # once; needs Python >= 3.11

export HALMOS_ALLOW_DOWNLOAD=1             # some checks fetch bitwuzla once

# FOUNDRY_PROFILE=halmos goes on each command, NOT exported: the profile points
# `test` at formal_verification/, so a later `forge test` in the same shell
# would run none of the regular suite and still report success.
FOUNDRY_PROFILE=halmos halmos              # everything, incl. the slow checks (hours)
FOUNDRY_PROFILE=halmos halmos --function 'check_(noRegretCertificate_one|custody_oneFillable)'   # CI: router job
FOUNDRY_PROFILE=halmos halmos --function check_custody_oneVenue   # ~1 h, local only
FOUNDRY_PROFILE=halmos halmos --contract SplitPlannerHalmos       # the planner, ~5 min
FOUNDRY_PROFILE=halmos halmos --function 'check_execute_[123]\('  # execution, ~2 min (4: ~12 min, 5: ~2 h)
FOUNDRY_PROFILE=halmos halmos --contract SplitGatherHalmos        # candidates, ~7 min

python3 formal_verification/no_regret_lemma.py     # the arithmetic half; needs z3-solver
python3 formal_verification/mutants.py             # mutation tests, see below (~1-2 h)
```

The `halmos` Foundry profile exists for one reason: Forge's default
`dynamic_test_linking` compiles `new Contract()` in tests into the
`vm.deployCode` cheatcode, which Halmos does not implement. `via_ir` stays on —
the router does not compile without it.

The default profile never compiles `formal_verification/` (only the `halmos`
profile points `test` at it), so the checks never slow down `forge test`.

### Mutation tests

A check that still passes on broken code proves nothing. `mutants.py` makes
one deliberate bug at a time in a temporary copy of the repo and runs the
check that should catch it. Each bug is an exact text replacement, and the
original text must match exactly once, so a mutant cannot silently fail to
apply. A counterexample means the mutant was **caught**. The mutation tables
below are its output.

```sh
python3 formal_verification/mutants.py --list            # every mutant, its group and its check
python3 formal_verification/mutants.py planner gather    # by group: noregret custody planner execution gather
python3 formal_verification/mutants.py sort-reversed     # one mutant
python3 formal_verification/mutants.py -j 2 --keep       # fewer parallel runs; keep trees and logs
```

It exits non-zero unless every mutant has its expected outcome. One mutant
is *expected* to survive: it approves Uniswap for 1 extra wei but keeps the
reset, so it is not a bug. It documents why the custody check does not flag
it. Add a mutant whenever a check is added or a bug is fixed. The fee and ETH
custody mutants belong with those checks (#118).

## No-regret: a split never does worse than all-Uniswap

**Property.** For every behaviour of the whitelisted venues, `swapSplitV1`
either reverts (the user keeps their funds) or delivers

    amountOut >= U(amountIn)

where `U(x)` is what the Uniswap fallback pays for `x`. Splitting can only
help.

**Assumed** — only about Uniswap, never about the venues:

| | Assumption | Where it lives |
|---|---|---|
| (a) | The quoter reports what the swap pays; nothing moves the pool mid-transaction | `mocks/SymUniswap.sol` — one table serves both |
| (b) | Average rate never improves with size: `x <= y => U(x)/x >= U(y)/y` (true of any concave curve through 0) | `no_regret_lemma.py`, `avg_rate_non_increasing` |
| (c) | Every Uniswap output the run sees fits in `uint128` | `SplitNoRegret.t.sol`, `vm.assume` |

(a) is the one an adversarial venue can break: its leg runs before the
coalesced Uniswap leg, so it could trade against the same pool first.
`amountOutMin` still protects the user, but the bound then holds only against
the pool as it stood when the Uniswap leg ran.

**How it is proven.** In two halves, because the arithmetic joining them is a
chain of products that bit-vector solvers cannot close (Yices times out at
300 s on the direct query even with one venue):

1. `SplitNoRegret.t.sol` (Halmos, router bytecode): every run that does not
   revert satisfies a **certificate** — every executed venue leg passed
   `_waterfall`'s gate against a Uniswap reference no larger than the order and
   delivered its pro-rata minimum; at most one leg is partial; and
   `amountOut = Σ venue deliveries + U(remainder)`. No assumption about
   Uniswap's prices goes into this half.
2. `no_regret_lemma.py` (Z3, unbounded integers): certificate + (b) ⇒
   `amountOut >= U(amountIn)`, for 0 to `MAX_LEGS` legs.

The certificate is stated in the same terms on both sides; keep them in sync.

**Bounds.** The Halmos half is verified end to end with **one** whitelisted
venue on both of the router's pricing paths, and with **two** venues on the
`IPropAMMFillable` path. Amounts go up to `uint128`; venue quotes and
deliveries are arbitrary:

| Check | Pricing path | Result (local) |
|---|---|---|
| `check_noRegretCertificate_oneVenue` | blind two-point probe, incl. `_probeDownToFillable` (`mocks/SymVenue.sol`) | PASS, ~3,000 paths, ~4 min |
| `check_noRegretCertificate_oneFillableVenue` | `IPropAMMFillable.quoteFillable` (`mocks/SymFillableVenue.sol`) | PASS, ~190 paths, ~17 s |
| `check_noRegretCertificate_twoFillableVenues` | `IPropAMMFillable`, two venues | PASS, ~20,000 paths, ~35 min on bitwuzla (local only) |
| `check_noRegretCertificate_twoVenues` | blind probe, two venues | does **not** finish: no result in 2 h (Yices) or 3 h (bitwuzla); not in CI |

The blind probe costs up to ten quotes per venue, each forking the run, and
that is what keeps the two-venue blind check from finishing. The fillable
path costs one quote per venue. Three fillable venues did not finish in 3 h
either (paths grow ~10x per venue). For more venues on either path, see the
step-by-step checks below.

The lemma holds for any number of legs up to `MAX_LEGS`.

**Mutation-tested.** The checks fail when the code is broken in the ways they
are meant to catch:

| Mutation | Caught by |
|---|---|
| `_waterfall` gate removed (every candidate placed) | Halmos certificate (C1), on both pricing paths |
| Refined reference quoted at twice the remainder (`s > amountIn`) | Halmos certificate (C1) |
| Full-leg `proRataMin` one wei short | Halmos certificate (C1) |
| Lemma without `s <= amountIn` | Z3 lemma A |
| Lemma allowing more than one partial leg | Z3 lemma C |

## Custody: nobody's tokens go missing

**Property** (`SplitCustody.t.sol`). Venues here are hostile
(`mocks/SymNastyVenue.sol`). On every quote and swap they try to pull either
token out of the router, push arbitrary amounts of either token into it, keep
or refund any part of a leg's input, and quote or deliver anything. The router
also starts out holding arbitrary dust of both tokens. Every `swapSplitV1`
that does not revert then ends with:

| | |
|---|---|
| K1 | the user paid exactly `amountIn` (from a balance larger than it) |
| K2 | the recipient received exactly the returned `amountOut`, and `amountOut >= amountOutMin` |
| K3 | Σ executed venue-leg inputs + the Uniswap input `== amountIn` |
| K4 | no venue pulled anything out of the router |
| K5 | the router's balance of each token changed by exactly what venues pushed into it: it kept none of the user's tokens and lost none of its dust |
| K6 | the router has no allowance left to any venue or to Uniswap |

A call that reverts moves nothing (EVM atomicity), so it needs no check.
Nothing is assumed about prices; `SymUniswap` pulls exactly its `amountIn`,
like the real `SwapRouter02`.

**Bounds.** One whitelisted venue. Amounts are capped (dust and user balance
at `uint128`, venue gifts at `uint64`) only so that no mint can overflow a
total supply, which would merely revert. Not covered: the ETH sentinel paths
(WETH wrap/unwrap) and `swapSplitWithFeeV1`.

| Check | Pricing path | Result (local) |
|---|---|---|
| `check_custody_oneFillableVenue` | `IPropAMMFillable.quoteFillable` | PASS, ~6,000 paths, ~6 min (in CI) |
| `check_custody_oneVenue` | blind two-point probe | PASS, ~48,000 paths, ~1 h (local only) |

**Mutation-tested** (against the fillable check):

| Mutation | Caught |
|---|---|
| Router approves each venue for 1 wei before its swap | yes |
| Router keeps 1 wei of the Uniswap leg's input | yes |
| Final `delivered >= amountOutMin` check removed | yes |
| Uniswap approved for `amountIn + 1` and the approval never reset | yes |
| Uniswap approved for `amountIn + 1`, reset kept | no — the reset clears it, so this is not a bug |

The R1 quote-phase balance check (`_planSplit`) is not exercised: a venue here
can only take router funds through an allowance, and K4/K6 show none exists.
R1 guards against a quote that lowers the router's balance by some other
route, which this mock does not model.

## Planner: the leg plan for many venues

The router-level checks above run with one venue, because the whole router
with two does not finish. The step where several venues interact is the
planning: sort the candidates, then waterfall them into legs. That step is
checked on its own (`SplitPlanner.t.sol`), on the router's real code
(`mocks/PlannerHarness.sol` only exposes `_waterfall` and
`SplitPlanner.sortByRateDesc`), with up to six arbitrary candidates.

Candidates are what `_gatherCandidates` emits: distinct venues,
`0 < fill <= amountIn`, `0 < out <= uint128.max`. Uniswap reference outputs
are `<= uint128.max`, assumption (c) above.

**`_waterfall`**, for any candidates in any order and any `amountIn`:

| | |
|---|---|
| W1 | the legs spend exactly `amountIn` |
| W2 | at most `MAX_LEGS` venue legs, then at most one Uniswap leg, last, with a positive input and `minOut == 0` |
| W3 | venue leg i is candidate i (no candidate is skipped to place a later one), its input is in `(0, fill]`, and `minOut == proRataMin(out, fill, input)` |
| W4 | only the last venue leg can be partial, and a partial leg leaves no Uniswap leg |
| W5 | every venue leg beat a Uniswap reference quote taken at a size `s` in `[1, amountIn]`: `out * s > U(s) * fill` |

W5 is certificate fact C1 of the no-regret proof, now for many legs.

**`sortByRateDesc`** returns a permutation of its input (nothing lost,
duplicated or altered), ordered by rate `out / fill`, highest first, with ties
going to the larger fill. The test states this order itself instead of
calling `SplitPlanner.betterThan`; reusing the comparator would accept a
broken one.

**`proRataMin`** is exact for a full leg (Halmos). It also rounds down, is
less than one wei below the exact share, and is monotone in the leg size:
lemma D in `no_regret_lemma.py`. Those three time out in the bit-vector
solvers but close at once over the integers. The integer proof is exact
here, because `out * leg < 2^256` wherever the router calls it, so EVM `DIV`
is floor division.

| Check | Candidates | Result (local) |
|---|---|---|
| `check_waterfall_shape_{1,2,3,6}` (W1–W4) | 1, 2, 3, 6 | PASS; 6 candidates: ~2,600 paths, ~1 min |
| `check_waterfall_gate_{1,2,3}` (W5) | 1, 2, 3 | PASS on bitwuzla; 3 candidates: ~900 paths, ~40 s (in CI) |
| `check_waterfall_gate_6` (W5) | 6 | PASS on bitwuzla, ~4,300 paths, ~5 min (local only) |
| `check_sort_{2,3,4}` | 2, 3, 4 | PASS; 4 candidates: ~5,600 paths, ~80 s |
| `check_proRataMin_fullLegIsQuote` | n/a | PASS |

Six candidates is one more than `MAX_LEGS`, so the leg cap is reached. The
gate checks run on **bitwuzla**, selected per check with `@custom:halmos`.
Their queries compare products of symbolic prices, which Yices handles badly:
with Yices, three candidates ran past 10 minutes on one query and two took
~80 s. Everything else stays on Yices, which is faster there (`check_execute_4`
times out on bitwuzla). Halmos downloads bitwuzla on first use, which needs
`HALMOS_ALLOW_DOWNLOAD=1`. It verifies the pinned release's sha256 first.

**Mutation-tested:**

| Mutation | Caught by |
|---|---|
| `_waterfall` price gate removed | `gate_2` |
| Re-check after refining the reference removed | `gate_2` |
| Leg not clamped to the remaining input | `shape_2` |
| Leg cap `legCount <= MAX_LEGS` (one too many) | `shape_6` |
| A candidate that covers the rest takes only half of it and the loop goes on | `shape_2` |
| `minOut` is the full quote even for a partial leg | `shape_2` |
| Sort comparator reversed | `sort_3` |
| Sort tie-break reversed | `sort_3` |
| Sort loses an element (the key moved to the front is not written back) | `sort_3` |

W3 compares `minOut` with the library's `proRataMin`, so a bug inside
`proRataMin` itself would get past W3. Only the full-leg check runs on that
code. Lemma D restates `out * leg / fill` by hand, and it stays valid only
while that formula matches the library.

## Execution: no-regret for many venues

`SplitNoRegret` proves the no-regret certificate end to end with one venue
only. The planner checks above show that the PLAN has the right shape for
many venues. `SplitExecution.t.sol` closes the step between them: it
**executes** such a plan, through the real `_executeLegs`, against several
venues that each deliver an arbitrary amount, so any subset of legs can fail
and fall back.

Input is any plan of the shape `_waterfall` is proven to emit, with one venue
leg per venue:
- each leg is in `(0, fill]` with the pro-rata `minOut`;
- only the last leg is partial;
- any remainder is one Uniswap leg, and then the last venue leg is full.

Every run that does not revert satisfies the certificate's execution facts:

| | |
|---|---|
| C1 | every executed venue leg is exactly its planned leg (same input, `> 0`) and delivered at least `floor(out * l / fill)` |
| C2 | at most one executed leg is partial |
| C3 | the failed legs and the Uniswap leg run as ONE Uniswap swap on exactly `amountIn - Σ executed inputs`, and `amountOut == Σ deliveries + U(rem)` (or no Uniswap swap and `amountOut == Σ deliveries` when nothing remains) |

The gate half of C1 (a Uniswap witness `out * s > U(s) * fill`) is a property
of the plan, W5 above. An executed leg is exactly its planned leg, so its
witness carries over. The checks leave the Uniswap samples out on purpose:
every "is this size an earlier sample?" lookup forked the run, and the
lemma needs nothing linking the witness to `U(rem)` beyond assumption (b).

**Together:** the planner checks (the plan has this shape), this check (its
execution yields the certificate) and the lemma (the certificate implies
`amountOut >= U(amountIn)`) give no-regret for several venues, once the
candidates themselves are shown well formed (next section).

| Check | Venues | Result (local) |
|---|---|---|
| `check_execute_{1,2,3}` | 1, 2, 3 | PASS; 3 venues: ~1,800 paths, ~95 s (in CI) |
| `check_execute_4` | 4 | PASS, ~12,000 paths, ~12 min (local only) |
| `check_execute_5` | 5 = `MAX_LEGS` | PASS, ~80,000 paths, ~2 h (local only, see below) |

The 5-venue run explored every path. Under the default 60 s per query, 21
queries timed out. Saved and re-run alone, all 21 were `unsat` (the slowest
took ~4 min), so the check carries its own 10-minute query timeout
(`@custom:halmos`).

**Mutation-tested** (against `check_execute_2`):

| Mutation | Caught |
|---|---|
| A failed leg's input is not sent to Uniswap | yes |
| Per-leg `minOut` check removed from `_dispatchVenue` | yes |
| Uniswap's output not added to `amountOut` | yes |
| Uniswap swaps only half of the remainder | yes |

## Candidates: what the planner is fed

The planner checks assume their candidates are well formed.
`SplitGather.t.sol` proves `_gatherCandidates` only emits such candidates,
for venues that quote anything at all. It covers both pricing paths: the
blind two-point probe (including the saturation walk-down) and
`IPropAMMFillable`. It also covers a hostile venue set. Every candidate
satisfies:

| | |
|---|---|
| G1 | its venue is a whitelisted venue from the set, never the Uniswap fallback (`_executeLegs` would run such a leg *as* the Uniswap leg), and no venue appears twice |
| G2 | `0 < fill <= amountIn` and `0 < out <= uint128.max`, the bounds the planner checks assume and the `proRataMin` no-overflow argument relies on |
| G3 | `(fill, out)` is a quote that venue actually returned, never a price the router made up or rescaled |

| Check | Venues | Result (local) |
|---|---|---|
| `check_gather_fillable_{1,3}` | 1, 3 fillable | PASS; 3: ~125 paths, ~7 s (in CI) |
| `check_gather_blind_1`, `check_gather_mixed_2` | 1 blind; 1 blind + 1 fillable | PASS; mixed: ~270 paths, ~20 s (in CI) |
| `check_gather_anyVenueSet` | 4 slots, each any of 2 venues / the fallback / a non-whitelisted address | PASS, ~3,400 paths, ~105 s (in CI) |
| `check_gather_blind_2` | 2 blind | PASS, ~2,000 paths, ~5 min (local only) |

`_collectVenues` reads an `EnumerableSet`, so in practice the set never holds
a duplicate, and holds the fallback only if an admin whitelisted it.
`check_gather_anyVenueSet` checks `_gatherCandidates`' own defences against
both anyway.

**Mutation-tested:**

| Mutation | Caught by |
|---|---|
| Duplicate venues not skipped | `anyVenueSet` |
| The fallback not skipped | `anyVenueSet` |
| `out <= uint128.max` filter removed (the fillable path's only bound) | `fillable_1` |
| An over-reporting `quoteFillable` clamped to `amountIn` instead of discarded | `fillable_1` |
| The saturation walk-down reports twice the size it quoted | `blind_1` |

## No-regret for many venues, all together

| Step | What is proven | Where |
|---|---|---|
| Quotes → candidates | G1–G3 | `SplitGather.t.sol` |
| Candidates → plan | W1–W5, sort | `SplitPlanner.t.sol` |
| Plan → execution | C1–C3 (execution half) | `SplitExecution.t.sol` |
| Certificate → `amountOut >= U(amountIn)` | lemmas A–D | `no_regret_lemma.py` |
| All of it at once | C1–C3, end to end | `SplitNoRegret.t.sol` (one venue; two on the fillable path) |

Each step is checked for up to `MAX_LEGS` venues or candidates (the planner
for one more), except where its table above says otherwise. The remaining
weak links:

- **The composition is by argument.** Each step's checked output is the next
  step's assumed input. One run covers the whole router only up to two
  venues, and only on the fillable path.
- **The blind-probe candidate check runs with up to 2 blind venues.** Blind
  venues are probed independently; the only cross-venue logic is dedupe and
  the fallback skip, which `check_gather_anyVenueSet` covers.
