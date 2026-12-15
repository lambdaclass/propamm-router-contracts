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
for a split swap, pointing to [`waitForSplitSwap`](#waitforsplitswap): a
transaction that calls the router's `swapSplitV1` / `swapSplitWithFeeV1`
directly, or one whose receipt carries more than one router `Swapped` event.
To check the first, it also fetches the transaction (one extra RPC call;
`swapAndWait` skips it, since it knows which function it sent).

A split sent through another contract (e.g. an aggregator) is only caught by
the second check. A one-leg split routed that way looks like a regular swap,
and with a frontend fee its decoded `amountOut` is the **gross** leg output,
since split legs emit gross amounts while regular swaps emit net ones. Decode
splits with `waitForSplitSwap`.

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
