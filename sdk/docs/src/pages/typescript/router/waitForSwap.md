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
when the receipt carries more than one router `Swapped` event: that is a
split swap, decode it with [`waitForSplitSwap`](#waitforsplitswap).

## Parameters

### hash

- **Type:** `Hash`

Hash returned by any swap method.

## waitForSplitSwap

Wait until a [split swap](/typescript/router/swap#split-swaps) is mined and
decode every leg from the router's `Swapped` events, in execution order, plus
`FrontendFeeCharged` when present. Logs from other addresses are ignored.

```ts
waitForSplitSwap(hash: Hash): Promise<SplitSwapResult>
```

```ts
const hash = await router.swapSplit(params);
const { amountOut, legs, fee } = await router.waitForSplitSwap(hash);
```

Returns [`SplitSwapResult`](/typescript/types#splitswapresult): `amountOut` is
the net amount delivered (the legs' gross outputs minus `fee.amount`).

Throws if the transaction reverted or emitted no `Swapped` event.
