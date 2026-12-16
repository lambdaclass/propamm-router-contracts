# quote

Best quote across all whitelisted venues and the Uniswap V3 fallback.

The router's quote functions are nonpayable on-chain, so the SDK calls them
through `eth_call` simulation — by default carrying the latest pAMM state
overrides plus their block number/timestamp, so venues quote fresh off-chain
liquidity.

```ts
quote(tokenIn: Address, tokenOut: Address, amountIn: bigint, opts?: QuoteOptions): Promise<Quote>
```

## Usage

::: code-group

```ts [example.ts]
import { parseEther } from "propamm/common/helpers";
import { ETH_SENTINEL, USDC } from "propamm/common/tokens";
import { router } from "./config";

const { amountOut, venue } = await router.quote(
  ETH_SENTINEL,
  USDC,
  parseEther("1"),
);
```

```ts [config.ts]
import { ContractClient } from "propamm/client";
import { PropAmmRouter } from "propamm/router";
import { mainnet } from "propamm/common/chains";

export const client = ContractClient.fromRpc({
  rpcUrl: "https://...",
  chain: mainnet,
});
export const router = new PropAmmRouter(client); // defaults to the mainnet router proxy
```

:::

## Returns

[`Quote`](/typescript/types#quote)

The best output amount and the venue that produced it; pin `venue` in a
follow-up [`swap`](/typescript/router/swap) via its `venues` option.

## Parameters

### tokenIn

- **Type:** `Address`

Token being sold, or `ETH_SENTINEL` for native ETH.

### tokenOut

- **Type:** `Address`

Token being bought, or `ETH_SENTINEL` for native ETH.

### amountIn

- **Type:** `bigint`

Exact input amount, in atomic units.

### opts (optional)

- **Type:** [`QuoteOptions`](/typescript/types#quoteoptions)

Per-call quote options.

```ts
const stale = await router.quote(ETH_SENTINEL, USDC, parseEther("1"), {
  overrides: null,
});
```

`venues` restricts the quote: a single entry quotes that venue directly,
several pick the best among them (must be non-empty when present). When no
listed venue can be priced, the call does **not** revert: it falls back to
the Uniswap V3 quote and reports the fallback router as `venue`.

```ts
import { PAMMS } from "propamm/common/pamms";

const pinned = await router.quote(ETH_SENTINEL, USDC, parseEther("1"), {
  venues: [PAMMS.fermi],
});
const subset = await router.quote(ETH_SENTINEL, USDC, parseEther("1"), {
  venues: [PAMMS.fermi, PAMMS.bebop],
});
```

## quoteSplit

Quote a [split swap](/typescript/router/swap#split-swaps). There is no
on-chain split quote, so the SDK **simulates** the swap with `eth_simulateV1`
under the same state and block overrides as `quote`. The simulated block runs
`approve(router, 0)`, `approve(router, amountIn)` and the split swap from
`opts.account`, with `amountOutMin = 0` and the account as recipient. ETH input
(`ETH_SENTINEL`) skips the approvals and attaches `amountIn` as `value`.

::: info
We're working on a better solution: an on-chain split quote function in the
router. Until it ships, `quoteSplit` simulates the swap as described here.
:::

```ts
quoteSplit(
  tokenIn: Address,
  tokenOut: Address,
  amountIn: bigint,
  opts?: SplitQuoteOptions,
): Promise<SplitQuote>
```

```ts
import { parseUnits } from "propamm/common/helpers";
import { USDC, WETH } from "propamm/common/tokens";
import { router } from "./config";

const { amountOut, legs, gasUsed, blockNumber } = await router.quoteSplit(
  USDC,
  WETH,
  parseUnits("50000", 6),
  { account: "0x..." }, // must hold 50,000 USDC
);
```

A runnable version lives in `examples/split-quote.ts`.

### Requirements

- **The RPC must implement `eth_simulateV1`.** Not every node does; on one
  that doesn't, `quoteSplit` throws
  `this RPC does not support eth_simulateV1, which quoteSplit needs`.
- **The account must hold `amountIn` of `tokenIn`** (or the ETH). Nonce and
  gas-price checks are off (`validation: false`) and the simulation sets its own
  allowance, but the router still pulls the input. `account` defaults to the
  client's signer; without either, `quoteSplit` throws.
- **With overrides, the node must have the parent of the snapshot's block.**
  The simulation builds on that block (the state Titan computed its overrides
  against) and simulates the snapshot's block on top of it; without
  overrides it builds on `latest`. A node lagging behind Titan returns an
  error rather than a quote.

### Returns

[`SplitQuote`](/typescript/types#splitquote)

- `amountOut`: the swap's return value, what the recipient receives, **net**
  of the fee when `frontendFee` is set. Without a fee it equals the legs'
  outputs; with a fee it equals the legs' outputs minus the fee for ETH
  output, and is at most that for an ERC-20 output (less when the token takes
  a cut on transfer).
- `legs`: the simulated legs in execution order, with gross outputs.
- `gasUsed`: gas used by the simulated swap call.
- `blockNumber`: the block number the node simulated, when overrides
  applied.

When the simulated swap reverts, `quoteSplit` throws the router's named error
(e.g. `TooManyVenues`, `ZeroAmount`), the same error type `quote` throws. Every
simulated call must succeed: a failing approval throws an error naming the
step, and an approval that returns anything other than `true` (or nothing, as
USDT does) throws too.

The simulation is also checked against the request, and `quoteSplit` throws
when it does not match:

- every leg's sender and recipient must be the account, and its tokens the
  requested `tokenIn` / `tokenOut`;
- the legs' inputs must add up to `amountIn`;
- a `FrontendFeeCharged` must be present exactly when a fee was requested
  and is due, with the requested recipient, `tokenOut` as its token, the
  account as payer, and `floor(legs' outputs × bps / 10000)` as its amount.
  The router floors the fee and skips the event when it rounds to zero, so a
  dust-sized output carries none;
- the return value must match the events as described under `amountOut`
  above;
- with overrides, the node must have simulated the snapshot's block number
  and timestamp;
- the router events are decoded strictly (exact topic count and data length),
  and a fee may not precede a leg.

These checks catch a simulation of a different trade, not a dishonest node:
the SDK trusts its RPC node's simulation output, and a node returning
contradictory fields is out of scope.

### A simulation, not a commitment

The quote is one simulation at one block. The router re-plans the split when
the transaction executes, so the executed legs and output can differ.
`amountOutMin` is the only protection, so set it tight (see
[Set `amountOutMin` tight](/typescript/router/swap#set-amountoutmin-tight)).

### opts (optional)

- **Type:** [`SplitQuoteOptions`](/typescript/types#splitquoteoptions)

`overrides` and `bebopDefault` work as in [`QuoteOptions`](/typescript/types#quoteoptions).
`account` is the simulated sender. `frontendFee` simulates
`swapSplitWithFeeV1`, so `amountOut` comes back net of the fee.
