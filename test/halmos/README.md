# Symbolic checks (Halmos)

Properties of the split / multi-leg path (`swapSplitV1`) proven over the real
router bytecode with [Halmos](https://github.com/a16z/halmos), for **every**
input and every behaviour of the venues, within the assumptions and bounds
stated below.

## Running

```sh
uv tool install halmos==0.3.3              # once; needs Python >= 3.11

FOUNDRY_PROFILE=halmos halmos              # everything, incl. the slow checks (hours)
FOUNDRY_PROFILE=halmos halmos --function 'check_(noRegretCertificate_one|custody_oneFillable)'   # what CI runs
FOUNDRY_PROFILE=halmos halmos --function check_custody_oneVenue   # ~1 h, local only

python3 test/halmos/no_regret_lemma.py     # the arithmetic half; needs z3-solver
```

The `halmos` Foundry profile exists for one reason: Forge's default
`dynamic_test_linking` compiles `new Contract()` in tests into the
`vm.deployCode` cheatcode, which Halmos does not implement. `via_ir` stays on —
the router does not compile without it.

`check_*` functions are ignored by `forge test`, so these never slow down the
regular suite.

## No-regret: a split never does worse than all-Uniswap

**Property.** Under the assumptions below, `swapSplitV1` either reverts (the
user keeps their funds) or delivers

    amountOut >= U(amountIn)

up to rounding (see (b)), where `U(x)` is what the Uniswap fallback pays for
`x`. Splitting can only help.

**Assumed** — about Uniswap; the venues can otherwise do anything:

| | Assumption | Where it lives |
|---|---|---|
| (a) | The quoter reports what the swap pays; nothing moves the pool mid-transaction | `mocks/SymUniswap.sol` — one table serves both |
| (b) | Average rate never improves with size: `x <= y => U(x)/x >= U(y)/y` (true of any concave curve through 0) | `no_regret_lemma.py`, `avg_rate_non_increasing` |
| (c) | Every Uniswap output the run sees fits in `uint128` | `SplitNoRegret.t.sol`, `vm.assume` |
| (d) | Every Uniswap reference quote the router takes succeeds | `mocks/SymUniswap.sol` — its quote never reverts |

(a) is one an adversarial venue can break: its leg runs before the
coalesced Uniswap leg, so it could trade against the same pool first.
`amountOutMin` still protects the user, but the bound then holds only against
the pool as it stood when the Uniswap leg ran.

(b) holds only up to rounding on real Uniswap V3, which rounds the fee up and
the output down. A 1 wei quote usually returns 0, so (b) fails at tiny sizes,
and at normal sizes the bound can be off by a few wei. The router never quotes
less than 1% of the order, so this only matters for orders of dust.

(d) is the other one an adversarial venue can break. If the reference quote in
`_waterfall` fails, `_tryQuote` returns 0 and every venue passes the gate. A
venue can cause that by burning gas in its own `quote`, so that the Uniswap
quote after it runs out of gas. `amountOutMin` still protects the user, but the
bound does not hold. Halmos does not model gas and `SymUniswap`'s quote never
fails, so this path is not checked.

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

**Bounds.** The Halmos half is **verified with one whitelisted venue**, on
both of the router's pricing paths, with arbitrary amounts up to `uint128`
and arbitrary venue quotes and deliveries:

| Check | Pricing path | Result (local) |
|---|---|---|
| `check_noRegretCertificate_oneVenue` | blind two-point probe, incl. `_probeDownToFillable` (`mocks/SymVenue.sol`) | PASS, ~3,000 paths, ~4 min |
| `check_noRegretCertificate_oneFillableVenue` | `IPropAMMFillable.quoteFillable` (`mocks/SymFillableVenue.sol`) | PASS, ~190 paths, ~17 s |
| `check_noRegretCertificate_twoVenues` | blind probe, two venues | does **not** finish (2-hour limit, no result); not in CI |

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
| K5 | the router's balance of each token changed by exactly what venues sent it, including input a venue sent back. It lost none of its dust. Input a venue sends back stays in the router until recovered with `rescueTokens` |
| K6 | the router has no allowance left to any venue or to Uniswap |

A call that reverts moves nothing (EVM atomicity), so it needs no check.
Nothing is assumed about prices; `SymUniswap` pulls exactly its `amountIn`,
like the real `SwapRouter02`.

**Bounds.** One whitelisted venue. Amounts are capped (dust and user balance
at `uint128`, venue gifts at `uint64`) only so that no mint can overflow a
total supply, which would merely revert. Not covered: the ETH sentinel paths
(WETH wrap/unwrap) and `swapSplitWithFeeV1`.

Re-entrancy is not modeled either: `SymNastyVenue` never calls back into the
router. The swap entry points are `nonReentrant`, and the unguarded quote
functions (`quoteV1`, `quoteVenueV1`, `quoteSelectedVenuesV1`) only read prices
and move no tokens.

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
