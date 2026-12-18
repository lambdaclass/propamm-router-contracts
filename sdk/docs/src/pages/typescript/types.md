# Types

Shared types across the TypeScript SDK. Import value types from
`propamm/router` / `propamm/client` / `propamm/overrides`;
primitives (`Address`, `Hash`, `Account`, `Chain`) re-export from the root.

## SwapParams

Common parameters shared by every [swap entrypoint](/typescript/router/swap).

```ts
interface SwapParams {
  tokenIn: Address;
  tokenOut: Address;
  amountIn: bigint;
  amountOutMin: bigint;
  recipient: Address;
  deadline: bigint;
}
```

- `tokenIn` — token being sold, or `ETH_SENTINEL` for native ETH (attaches
  `msg.value` automatically).
- `tokenOut` — token being bought; `ETH_SENTINEL` delivers native ETH.
- `amountIn` — exact input amount, in atomic units.
- `amountOutMin` — minimum acceptable output (net of the frontend fee, when
  one is passed); derive from a quote with `applySlippage`.
- `recipient` — receiver of `tokenOut`.
- `deadline` — unix timestamp after which the swap is invalid; build with
  `deadlineIn`.

## Quote

Result of every quote method.

```ts
interface Quote {
  amountOut: bigint;
  venue: Address;
}
```

- `amountOut` — the quoted output amount, in atomic units.
- `venue` — the venue that produced the quote (or the Uniswap fallback
  router); pin it in a follow-up [`swap`](/typescript/router/swap) via
  [`SwapOptions.venues`](#swapoptions) to execute against it.

## SwapResult

Decoded outcome of a mined swap, from
[`waitForSwap`](/typescript/router/waitForSwap) or `swapAndWait`.

```ts
interface SwapResult {
  hash: Hash;
  receipt: TransactionReceipt;
  amountIn: bigint;
  amountOut: bigint;
  executedVenue: Address;
  recipient: Address;
  fee?: FeeCharged;
}
```

- `hash` / `receipt` — the mined transaction and its receipt. `hash` is the
  receipt's `transactionHash`, which differs from the hash passed in when the
  transaction was replaced (sped up or cancelled) in the mempool.
- `amountIn` — input pulled from the sender (from the `Swapped` event).
- `amountOut` — output delivered to the recipient, net of any fee.
- `executedVenue` — the venue that actually filled, or the Uniswap fallback
  router.
- `recipient` — who received `tokenOut`.
- `fee` — present when the swap charged a frontend fee (from
  `FrontendFeeCharged`).

## FeeCharged

Frontend fee a mined swap actually charged, from its `FrontendFeeCharged`
event.

```ts
interface FeeCharged {
  recipient: Address;
  amount: bigint;
}
```

## SplitLeg

One leg of a [split swap](/typescript/router/swap#split-swaps), from its
router `Swapped` event.

```ts
interface SplitLeg {
  venue: Address;
  amountIn: bigint;
  amountOut: bigint;
}
```

- `venue` — the venue that filled the leg, or the Uniswap fallback router for
  the remainder leg.
- `amountIn` — input assigned to the leg.
- `amountOut` — the leg's **gross** output, before any frontend fee.

## SplitSwapResult

Decoded outcome of a mined split swap, from
[`waitForSplitSwap`](/typescript/router/waitForSwap#waitforsplitswap) or
`swapSplitAndWait`.

```ts
interface SplitSwapResult {
  hash: Hash;
  receipt: TransactionReceipt;
  amountIn: bigint;
  amountOut: bigint;
  legs: SplitLeg[];
  recipient: Address;
  fee?: FeeCharged;
}
```

- `hash` / `receipt` — as in [`SwapResult`](#swapresult): `hash` is the mined
  receipt's `transactionHash`.
- `amountIn` — sum of the legs' inputs.
- `amountOut` — **net** output as emitted: the sum of the legs' outputs minus
  `fee.amount`. With a fee and an output token that takes a cut on transfer,
  the recipient receives less; the router emits no event carrying that amount.
- `legs` — executed legs in execution order; the Uniswap remainder, if any, is
  last.
- `fee` — present when the swap charged a frontend fee.

## SplitSwapOptions

Per-swap options accepted by [`swapSplit`](/typescript/router/swap#split-swaps)
and `swapSplitAndWait`.

```ts
interface SplitSwapOptions {
  frontendFee?: FrontendFee;
  gasLimit?: bigint;
}
```

- `frontendFee` — skim a [frontend fee](#frontendfee) from the output; routes
  the call through `swapSplitWithFeeV1`.
- `gasLimit` — explicit transaction gas limit; read the effective value with
  [`gasLimitForSplit`](/typescript/router/swap#gas).

There is no `venues` option: a split always plans over the whole whitelist.

## SplitQuote

Result of [`quoteSplit`](/typescript/router/quote#quotesplit).

```ts
interface SplitQuote {
  amountOut: bigint;
  legs: SplitLeg[];
  gasUsed: bigint;
  blockNumber?: bigint;
}
```

- `amountOut` — the simulated swap's return value: what the recipient
  receives, **net** of the fee when one is set.
- `legs` — simulated legs in execution order (gross outputs).
- `gasUsed` — gas used by the simulated swap call.
- `blockNumber` — the block number the node simulated, when overrides
  applied.

## SplitQuoteOptions

Per-call options accepted by [`quoteSplit`](/typescript/router/quote#quotesplit).

```ts
interface SplitQuoteOptions {
  overrides?: OverridesSource | OverridesSnapshot | null;
  bebopDefault?: boolean;
  account?: Address;
  frontendFee?: FrontendFee;
}
```

- `overrides` / `bebopDefault` — as in [`QuoteOptions`](#quoteoptions).
- `account` — simulated sender; must hold `amountIn` of `tokenIn`. Defaults
  to the client's signer address.
- `frontendFee` — simulate `swapSplitWithFeeV1` with this fee.

## SwapOptions

Per-swap options, accepted by [`swap`](/typescript/router/swap) and
`swapAndWait`.

```ts
interface SwapOptions {
  venues?: readonly Address[];
  frontendFee?: FrontendFee;
  gasLimit?: bigint;
}
```

- `venues` — restrict the swap to these venues: a single entry executes
  through that venue directly, several re-quote on-chain and fill via the
  best of them. Must be non-empty when present; omit to swap through the
  best-quoting venue overall.
- `frontendFee` — skim a [frontend fee](#frontendfee) from the output;
  routes the call through the contract's `WithFee` selector.
- `gasLimit` — explicit transaction gas limit, in gas units. Overrides the
  hardcoded per-function default (see [swap](/typescript/router/swap#gas-limits));
  read the effective value with [`gasLimitFor`](/typescript/router/swap#gaslimitfor).

## FrontendFee

Frontend fee skimmed from a swap's output; pass via
[`SwapOptions.frontendFee`](#swapoptions). Validated before the swap is
sent.

```ts
interface FrontendFee {
  bps: number;
  recipient: Address;
}
```

- `bps` — fee in basis points of the output token, an integer in
  `[1, MAX_FEE_BPS]` (`MAX_FEE_BPS = 100`, i.e. 1%).
- `recipient` — receives the fee in `tokenOut`; must not be the zero
  address.

## QuoteOptions

Per-call options accepted by [`quote`](/typescript/router/quote).

```ts
interface QuoteOptions {
  overrides?: OverridesSource | OverridesSnapshot | null;
  bebopDefault?: boolean;
  venues?: readonly Address[];
}
```

- `overrides` — replace the router's attached overrides source for this call:
  another source, a fixed snapshot, or `null` to quote raw on-chain state.
- `bebopDefault` — set `false` to keep Bebop's raw on-chain slot instead of
  zeroing it when the snapshot has no Bebop entry (default `true`).
- `venues` — restrict the quote to these venues: a single entry quotes that
  venue directly, several pick the best among them. Must be non-empty when
  present.

## CallParams

Parameters of `ContractClient.call` — an `eth_call` simulation with optional
overrides.

```ts
interface CallParams {
  address: Address;
  abi: Abi;
  functionName: string;
  args?: unknown[];
  value?: bigint;
  stateOverride?: StateOverride;
  blockNumber?: bigint;
  blockTimestamp?: bigint;
}
```

- `stateOverride` — state overrides applied to the call (third `eth_call`
  parameter, viem format; see `toStateOverride`).
- `blockNumber` / `blockTimestamp` — pin the simulated `block.number` /
  `block.timestamp` (block overrides, fourth parameter).

## OverridesSnapshot

A parsed pAMM state-override payload, returned by every source's
`getOverrides()`.

```ts
interface OverridesSnapshot {
  blockNumber?: bigint;
  timestampNs?: bigint;
  perPamm: Record<Address, Record<Address, Record<Hex, Hex>>>;
}
```

- `blockNumber` — block the overrides were generated against; quotes pin the
  simulation to it.
- `timestampNs` — generation time in nanoseconds since epoch; quotes pin the
  simulated `block.timestamp` to it.
- `perPamm` — pAMM address → overridden contract → storage slot → value.

## OverridesSource

The interface both override sources implement — implement it to plug in a
custom source.

```ts
interface OverridesSource {
  getOverrides(): Promise<OverridesSnapshot | undefined>;
  close?(): void;
}
```

## PriceLevelsSnapshot

A parsed price-levels payload, returned by every source's `getPriceLevels()`.

```ts
interface PriceLevelsSnapshot {
  blockNumber?: bigint;
  slot?: bigint;
  timestampNs?: bigint;
  pamms: PammPriceLevels[];
}
```

- `blockNumber` — block the levels were generated against.
- `slot` — beacon slot the levels were generated against.
- `timestampNs` — generation time in nanoseconds since epoch (approximate —
  JSON serialization loses sub-millisecond precision for large values).
- `pamms` — per-pAMM order books.

## PammPriceLevels

One pAMM's price levels across all pairs it quotes.

```ts
interface PammPriceLevels {
  pamm: Address;
  pairs: PairPriceLevels[];
}
```

## PairPriceLevels

The order book a pAMM quotes for one `tokenIn`/`tokenOut` pair.

```ts
interface PairPriceLevels {
  tokenIn: Address;
  tokenOut: Address;
  orderBook: PriceLevel[];
}
```

## PriceLevel

One rung of a pair's order book.

```ts
interface PriceLevel {
  amountIn: bigint;
  amountOut: bigint;
  variant?: "Simulated" | "Interpolated";
}
```

- `amountIn` / `amountOut` — amounts in atomic units.
- `variant` — only set when parsing the deprecated v1 payload: `"Simulated"`
  means the rung came from an EVM simulation, `"Interpolated"` from a linear
  spline between simulated rungs. The v2 feed doesn't say.

## TitanQuote

Result of `getQuote` / `getQuoteVenue` (`titan_getPammQuote` /
`titan_getPammQuoteVenue`).

```ts
interface TitanQuote {
  tokenIn: Address;
  tokenOut: Address;
  amountIn: bigint;
  amountOut: bigint;
  pamm: Address;
  router: Address;
  blockNumber?: bigint;
  slot?: bigint;
  timestampNs?: bigint;
}
```

- `pamm` — pAMM that produced the quote.
- `router` — router associated with the quote.

## PriceLevelsSource

The interface both price-level sources implement — implement it to plug in a
custom source.

```ts
interface PriceLevelsSource {
  getPriceLevels(): Promise<PriceLevelsSnapshot | undefined>;
  close?(): void;
}
```
