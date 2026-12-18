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
fee decodes correctly as a regular swap. So does a one-leg split sent with a
fee that rounds to zero, since it emits no fee event; with an output token
that takes a cut on transfer it then reports what reached the router, which
can exceed what the recipient got.

Router `Swapped` / `FrontendFeeCharged` logs are decoded strictly (exact topic
count and data length): a malformed one throws instead of being skipped.

The result's `hash` is the mined receipt's `transactionHash`. viem's waiter
follows a transaction replaced in the mempool (sped up or cancelled), so it
can differ from the hash passed in.

## Parameters

### hash

- **Type:** `Hash`

Hash returned by any swap method.

## waitForSplitSwap

Wait until a [split swap](/typescript/router/swap#split-swaps) is mined and
decode every leg from the router's `Swapped` events, in execution order, plus
`FrontendFeeCharged` when present. Logs from other addresses are ignored.

It expects a transaction that executed exactly one split. It throws when a
router `FrontendFeeCharged` comes before a `Swapped` (a regular fee swap, or
several swaps), on more than one `FrontendFeeCharged`, and when the legs
disagree on sender, tokens or recipient. Several router swaps by the same
sender for the same pair and recipient in one transaction (e.g. batched by a
wallet contract) cannot be separated and are reported as one.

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
less; the router emits no event carrying that amount. As with `waitForSwap`,
`hash` is the mined receipt's `transactionHash`.

Throws if the transaction reverted or emitted no `Swapped` event.
