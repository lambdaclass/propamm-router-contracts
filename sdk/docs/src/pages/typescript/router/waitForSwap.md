# waitForSwap

Wait until a swap transaction is mined and decode its outcome from the
router's `Swapped` (and, when present, `FrontendFeeCharged`) events.

```ts
waitForSwap(hash: Hash): Promise<SwapResult>
```

## Usage

```ts
const hash = await router.swap(params);
await router.waitForSwap(hash);
```

## Returns

[`SwapResult`](/typescript/types#swapresult)

The decoded swap outcome.

Throws if the transaction reverted or emitted no `Swapped` event. Also throws
when the router's logs are not one regular swap, reading them in log order:

- more than one router `Swapped` event: a [split swap](#waitforsplitswap), or
  several swaps in one transaction;
- a `FrontendFeeCharged` **after** the `Swapped`: a split swap with a fee.
  Regular fee swaps emit the fee first, and split legs report gross amounts,
  so decoding it here would report the gross output as `amountOut`.

Both checks read only the receipt, so they hold whether the swap was sent to
the router directly or through another contract. A one-leg split without a
fee decodes correctly as a regular swap.

Router `Swapped` / `FrontendFeeCharged` logs are decoded strictly: a malformed
one throws instead of being skipped.

## Parameters

### hash

- **Type:** `Hash`

Hash returned by any swap method.

## waitForSplitSwap

Wait until a [split swap](/typescript/router/swap#split-swaps) is mined and
decode every leg from the router's `Swapped` events, in execution order, plus
`FrontendFeeCharged` when present. Logs from other addresses are ignored.

It expects exactly one split. It throws when a router `FrontendFeeCharged`
comes before a `Swapped` (a regular fee swap, or several swaps), on more than
one `FrontendFeeCharged`, and when the legs disagree on sender, tokens or
recipient. Several fee-less splits of the same trade in one transaction (e.g.
batched by a wallet contract) cannot be told apart from one split.

```ts
waitForSplitSwap(hash: Hash): Promise<SplitSwapResult>
```

```ts
const hash = await router.swapSplit(params);
const { amountOut, legs, fee } = await router.waitForSplitSwap(hash);
```

Returns [`SplitSwapResult`](/typescript/types#splitswapresult): `amountOut` is
the net amount as emitted (the legs' gross outputs minus `fee.amount`). With a
fee and an output token that takes a cut on transfer, the recipient receives
less; the router emits no event carrying that amount.

Throws if the transaction reverted or emitted no `Swapped` event.
