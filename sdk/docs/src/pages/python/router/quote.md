# quote

Best quote across all whitelisted venues and the Uniswap V3 fallback.

The router's quote functions are nonpayable on-chain, so the SDK calls them
through `eth_call` simulation — by default carrying the latest pAMM state
overrides plus their block number/timestamp, so venues quote fresh off-chain
liquidity.

```python
async def quote(
    self,
    token_in: str,
    token_out: str,
    amount_in: int,
    opts: QuoteOptions | None = None,
) -> Quote
```

## Usage

::: code-group

```python [example.py]
from propamm.common.helpers import parse_ether
from propamm.common.tokens import ETH_SENTINEL, USDC
from config import router

quote = await router.quote(ETH_SENTINEL, USDC, parse_ether("1"))
```

```python [config.py]
from propamm import ContractClient, PropAmmRouter

client = ContractClient("https://...")
router = PropAmmRouter(client, "0x...")  # router proxy
```

:::

## Returns

[`Quote`](/python/types#quote)

The best output amount and the venue that produced it; pin `venue` in a
follow-up [`swap`](/python/router/swap) via its `venues` option.

## Parameters

### token_in

- **Type:** `str`

Address of the token being sold, or `ETH_SENTINEL` for native ETH.

### token_out

- **Type:** `str`

Address of the token being bought, or `ETH_SENTINEL` for native ETH.

### amount_in

- **Type:** `int`

Exact input amount, in atomic units.

### opts (optional)

- **Type:** [`QuoteOptions`](/python/types#quoteoptions)

Per-call quote options.

```python
from propamm import QuoteOptions

stale = await router.quote(
    ETH_SENTINEL, USDC, parse_ether("1"), QuoteOptions(overrides=None)
)
```

`overrides` can also point at an explicit source — a streaming WebSocket
source, or a fetch-on-demand JSON-RPC source:

```python
from propamm import QuoteOptions
from propamm.overrides import OverridesRpcSource, OverridesWsSource

# a streaming WebSocket source…
overrides = OverridesWsSource(url="wss://eu.data.titanbuilder.xyz/ws/pamm_quote_stream_v2")

# …or a fetch-on-demand JSON-RPC source:
overrides = OverridesRpcSource(url="https://eu.data.titanbuilder.xyz/data")

quote = await router.quote(
    ETH_SENTINEL, USDC, parse_ether("1"), QuoteOptions(overrides=overrides)
)
```

`venues` restricts the quote: a single entry quotes that venue directly,
several pick the best among them (must be non-empty when present). When no
listed venue can be priced, the call does **not** raise: it falls back to the
Uniswap V3 quote and reports the fallback router as `venue`.

```python
from propamm.common.pamms import BEBOP, FERMI

pinned = await router.quote(
    ETH_SENTINEL, USDC, parse_ether("1"), QuoteOptions(venues=[FERMI])
)
subset = await router.quote(
    ETH_SENTINEL, USDC, parse_ether("1"), QuoteOptions(venues=[FERMI, BEBOP])
)
```

## quote_split

Quote a [split swap](/python/router/swap#split-swaps). The router has no
on-chain split quote, so `quote_split` **simulates the swap itself** with
`eth_simulateV1`, from `opts.account`, in one simulated block.

::: info
We're working on a better solution: an on-chain split quote function in the
router. Until it ships, `quote_split` simulates the swap as described here.
:::

```python
async def quote_split(
    self,
    token_in: str,
    token_out: str,
    amount_in: int,
    opts: SplitQuoteOptions | None = None,
) -> SplitQuote
```

```python
from propamm import SplitQuoteOptions
from propamm.common.tokens import USDC, WETH

quote = await router.quote_split(
    USDC, WETH, 50_000 * 10**6, SplitQuoteOptions(account="0x...")  # holds >= 50,000 USDC
)
print(quote.amount_out, quote.gas_used)
for leg in quote.legs:
    print(leg.venue, leg.amount_in, leg.amount_out)
```

**Returns** [`SplitQuote`](/python/types#splitquote). `amount_out` is the swap's
return value: what the recipient receives, net of the fee when
`opts.frontend_fee` is set. For a fee split with an ERC-20 output it is the
recipient's measured balance change, so an output token that takes a cut on
transfer returns less than the legs' output minus the fee. `legs` are the
router's `Swapped` events from the simulated swap, in order, with gross
amounts. `gas_used` is the simulated swap's gas. `block_number` is the
simulated block's number as the node reports it, when overrides set one.

How the simulation is built:

- **Overrides.** It uses the same pAMM state overrides and block number/time as
  [`quote`](#opts-optional), resolved from `opts.overrides` /
  `opts.bebop_default`. With overrides, the simulated block builds on the
  parent of the overrides' block. With `overrides=None` (or no snapshot) it
  builds on `latest` with no state or block overrides.
- **Calls.** ERC-20 input runs `approve(router, 0)`, then
  `approve(router, amount_in)` (USDT rejects a non-zero to non-zero approve),
  then the swap. Native ETH input (`ETH_SENTINEL`) runs only the swap, with
  `value = amount_in`. The swap is `swapSplitV1`, or `swapSplitWithFeeV1` with
  `opts.frontend_fee`. It uses `amount_out_min = 0`, `recipient = account`, and
  a deadline one hour past the simulated block time.
- **Account.** It defaults to the client's signer. A read-only client must pass
  `SplitQuoteOptions.account`. The simulation runs with `validation: false`, so
  no nonce or gas-fee checks apply, but balances are real: **the account must
  hold `amount_in` of `token_in`** (plus the ETH for an ETH-input swap).

**Errors.** A reverted swap raises the router's named `RevertError` (e.g.
`IdenticalTokens()`), the same error type as `quote`. Every simulated call must
succeed: a failing approval raises a `RevertError` naming the step (for example
`approve(router, 0)`), and so does an approval that returns `false`. An
approval that returns no data, as USDT's does, is accepted. An RPC that does
not implement `eth_simulateV1` raises a `ClientError` saying so; ethrex is one
such node.

The result is also checked against the request. Any mismatch, including router
events that decode as more than one swap or that are malformed, raises a
`ClientError` (never an `InvalidInputError`, which only flags bad arguments):

- every leg's sender and recipient are `account`, and its tokens are
  `token_in` / `token_out`;
- the legs' inputs add up to `amount_in`;
- the fee is `floor(gross * bps / 10000)`, where `gross` is the legs' summed
  output and `bps` is `opts.frontend_fee.bps`. Its `FrontendFeeCharged` must
  carry exactly that amount, paid in `token_out` by `account` to the fee
  recipient. The router skips the event when the fee rounds to zero, so a
  dust-sized output carries none, and none is accepted only then;
- the return value is exactly `gross` for `swapSplitV1`, and exactly
  `gross - fee` for `swapSplitWithFeeV1` with an `ETH_SENTINEL` output. For
  an ERC-20 output with a fee it is at most `gross - fee`;
- with overrides, the node simulated the requested block number and
  timestamp.

**Trust boundary.** These checks catch a simulation of a different trade or
block, not a dishonest node: the SDK trusts its RPC node's `eth_simulateV1`
output, and a node that returns contradictory fields (say, a successful status
alongside an error) is out of scope. Quote against a node you trust.

**A quote is one block's plan.** The router re-plans the split when the swap
executes, so the executed legs can differ from the quoted ones.
`amount_out_min` is the only protection; derive it tightly from
`quote.amount_out` (see [Split swaps](/python/router/swap#split-swaps)).
