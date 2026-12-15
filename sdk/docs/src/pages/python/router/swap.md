# swap

Swap through the best-quoting venue; falls back to Uniswap V3 if the chosen
venue fails to fill. Returns the transaction hash — pair with
[`wait_for_swap`](/python/router/wait_for_swap), or use `swap_and_wait` to do
both in one call.

```python
async def swap(self, params: SwapParams, opts: SwapOptions | None = None) -> str
async def swap_and_wait(self, params: SwapParams, opts: SwapOptions | None = None) -> SwapResult
```

## Usage

::: code-group

```python [example.py]
from propamm import SwapParams
from propamm.common.helpers import apply_slippage, deadline_in, parse_ether
from propamm.common.tokens import ETH_SENTINEL, USDC
from config import account, router

amount_in = parse_ether("1")
quote = await router.quote(ETH_SENTINEL, USDC, amount_in)

tx_hash = await router.swap(
    SwapParams(
        token_in=ETH_SENTINEL,
        token_out=USDC,
        amount_in=amount_in,
        amount_out_min=apply_slippage(quote.amount_out, 50),
        recipient=account.address,
        deadline=deadline_in(300),
    )
)
```

```python [config.py]
from propamm import ContractClient, PropAmmRouter
from propamm.common.accounts import account_from_key

account = account_from_key("0x...")
client = ContractClient("https://...", account=account)
router = PropAmmRouter(client, "0x...")
```

:::

## Returns

`str`

The transaction hash. Gas is estimated before sending, so reverts surface as
errors without spending gas.

## swap_and_wait

Same parameters; additionally waits for the receipt and decodes the outcome.
Returns [`SwapResult`](/python/router/wait_for_swap#returns).

```python
result = await router.swap_and_wait(SwapParams(...))
```

## Parameters

### params

- **Type:** [`SwapParams`](/python/types#swapparams)

The parameters shared by every swap entrypoint — see the type for
field-by-field docs. Derive `amount_out_min` from a quote with
`apply_slippage`, and `deadline` with `deadline_in`.

```python
tx_hash = await router.swap(
    SwapParams(
        # ...
        amount_out_min=apply_slippage(quote.amount_out, 50),  # quote - 0.5%
    )
)
```

### opts (optional)

- **Type:** [`SwapOptions`](/python/types#swapoptions)

Per-swap options: restrict the venues and/or charge a frontend fee.

`venues` restricts the swap: a single entry executes through that venue
directly (raising `UnknownVenue` on a non-venue address), several re-quote
on-chain and fill via the best of them. Must be non-empty when present; omit
to swap through the best-quoting venue overall.

```python
from propamm import SwapOptions
from propamm.common.pamms import BEBOP, FERMI, KIPSELI

# exactly this venue
tx_hash = await router.swap(params, SwapOptions(venues=[KIPSELI]))

# best of a subset
tx_hash2 = await router.swap(params, SwapOptions(venues=[FERMI, BEBOP]))
```

`frontend_fee` skims a fee from the output token, paid to its `recipient`.
`bps` must be an integer in `[1, MAX_FEE_BPS]` (100 = 1%) — validated before
sending. With a fee, `amount_out_min` is the **net** minimum the recipient
must receive after the fee, and the decoded result's `fee` field (via
[`wait_for_swap`](/python/router/wait_for_swap)) carries the charged amount and
recipient.

```python
from propamm import FrontendFee, SwapOptions

tx_hash = await router.swap(
    params,
    SwapOptions(frontend_fee=FrontendFee(bps=25, recipient="0x...")),  # 0.25%
)
```

`gas_limit` sets an explicit transaction gas limit, overriding the per-function
default described below.

```python
tx_hash = await router.swap(params, SwapOptions(gas_limit=5_000_000))
```

## Gas limits

Swaps attach a **hardcoded per-function gas limit** and skip node gas
estimation. Estimation runs against the current state, but the swap can take a
heavier branch when it executes, so an estimate can under-shoot and the
transaction runs out of gas. The hardcoded limits are a worst-case bound plus
headroom, tiered by how much quoting each entrypoint does on-chain (a single
named venue is cheapest; a split, which probes every venue and executes
several legs, is highest):

| Venues | Without fee | With fee |
|---|---:|---:|
| all (no `venues`) | 4,500,000 | 4,700,000 |
| several | 4,500,000 | 4,700,000 |
| one | 2,100,000 | 2,200,000 |
| split (`swap_split`) | 7,400,000 | 7,500,000 |

The bound covers every whitelisted venue's costliest quote, the costliest
execution path (a venue under-fills and the Uniswap fallback runs), and the fee
skim. A transaction is only charged for the gas it uses, but the sender's
balance must cover the limit times the max fee per gas.

The split row is not such a bound: split planning gas grows with the order
size and with the whitelist, so no fixed limit covers every order. It was
sampled on USDC↔WETH against the live 14-venue whitelist and covers splits up
to about $1M (the most a $1M split needed was about 6.3M gas). A $2.5M split
needed 7.7M–23.2M (median 10.4M), so for larger orders set
`SplitSwapOptions.gas_limit`. EIP-7825 caps any transaction at 16,777,216 gas,
so a split that needs more cannot execute at all: size the order down or use
`swap`. In those runs, a split given less gas than it needed reverted rather
than filling differently.

Pass [`SwapOptions.gas_limit`](/python/types#swapoptions) to override the
default for a call (`SplitSwapOptions.gas_limit` for `swap_split`).

`gas_limit_for_split(opts=None)` returns the limit `swap_split` will attach:
`opts.gas_limit` when set, otherwise the split row above. It makes no RPC call.

## Split swaps

`swap_split` splits one exact-input swap across several venues. The router
plans the split **on-chain**, in the same transaction. It probes every
whitelisted venue, places up to `MAX_LEGS` (5) propAMM legs, and sends any
remainder to Uniswap V3 as one leg. The input of a leg that fails at execution
joins that Uniswap remainder. A split always plans over the whole whitelist, so
there is no `venues` option.

```python
async def swap_split(self, params: SwapParams, opts: SplitSwapOptions | None = None) -> str
async def swap_split_and_wait(
    self, params: SwapParams, opts: SplitSwapOptions | None = None
) -> SplitSwapResult
```

```python
from propamm import (
    FrontendFee,
    SplitQuoteOptions,
    SplitSwapOptions,
    SwapParams,
    TransactionRevertedError,
)
from propamm.common.helpers import apply_slippage, deadline_in
from propamm.common.tokens import USDC, WETH
from config import account, client, router

amount_in = 50_000 * 10**6
fee = FrontendFee(bps=10, recipient="0x...")
# Quote with the same fee, so the net amount_out_min comes from a net quote.
quote = await router.quote_split(
    USDC, WETH, amount_in, SplitQuoteOptions(account=account.address, frontend_fee=fee)
)

# The split pulls USDC when it executes, so wait for the approval to succeed first.
approval = await router.approve(USDC, amount_in)
receipt = await client.wait_for_transaction(approval)
if receipt["status"] != 1:
    raise TransactionRevertedError(approval, receipt)
result = await router.swap_split_and_wait(
    SwapParams(
        token_in=USDC,
        token_out=WETH,
        amount_in=amount_in,
        amount_out_min=apply_slippage(quote.amount_out, 30),
        recipient=account.address,
        deadline=deadline_in(300),
    ),
    SplitSwapOptions(frontend_fee=fee),
)
for leg in result.legs:
    print(leg.venue, leg.amount_in, leg.amount_out)
```

`params` is the same [`SwapParams`](/python/types#swapparams) as `swap`. Native
ETH input attaches `msg.value` the same way, and ERC-20 input needs a prior
[`approve`](/python/router/approve). [`SplitSwapOptions`](/python/types#splitswapoptions)
takes only `frontend_fee` (sent as `swapSplitWithFeeV1`, validated like
`swap`'s) and `gas_limit`.

**Legs and fee.** The router emits one `Swapped` event per executed leg, in
execution order, with the Uniswap remainder (if any) last. Its venue is the
fallback router address. [`wait_for_split_swap`](/python/router/wait_for_swap#wait-for-split-swap)
decodes these into a [`SplitSwapResult`](/python/types#splitswapresult). Each
leg's `amount_out` is **gross** of the frontend fee, and the fee is charged once,
after the legs. The result's `amount_out` is the sum of the legs' output minus
`fee.amount`, as emitted. That is what the recipient receives, except for a fee
split whose output token takes a cut on transfer: the router measures the
smaller delivered amount but does not emit it.

**Set `amount_out_min` tight.** It bounds the *total* (net) output and is the
only protection a split has. A [`quote_split`](/python/router/quote#quote-split)
simulates one block's plan, but the router re-plans when the transaction
executes, so the legs can differ. A leg that fails is merged into the Uniswap
remainder, and that remainder is floored only by the shortfall against
`amount_out_min`. When the other legs already clear the minimum, which is the
common case, the merged slice is exposed to MEV. The contract's own note says
`amount_out_min` is "the ONLY lever here and should be set tight".

**Availability.** Both split entrypoints revert `TooManyVenues` once the
whitelist exceeds `max_split_venues()`. Check
[`is_split_available()`](/python/router/views#is-split-available) first; it
does not cover a paused router, where both revert `EnforcedPause()`.
