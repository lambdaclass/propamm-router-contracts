# wait_for_swap

Wait until a swap transaction is mined and decode its outcome from the
router's `Swapped` (and, when present, `FrontendFeeCharged`) events.

```python
async def wait_for_swap(self, tx_hash: str) -> SwapResult
```

## Usage

```python
tx_hash = await router.swap(params)
await router.wait_for_swap(tx_hash)
```

## Returns

[`SwapResult`](/python/types#swapresult)

The decoded swap outcome.

Raises if the transaction reverted or emitted no `Swapped` event. Split swaps
raise an `InvalidInputError` pointing to
[`wait_for_split_swap`](#wait-for-split-swap) instead of reporting one leg as
the whole swap. It catches a receipt with more than one router `Swapped`
event (which may also be several separate swaps in one transaction, such as an
aggregator's multi-hop route), and a transaction that calls `swapSplitV1` /
`swapSplitWithFeeV1` on the router directly (`wait_for_swap` fetches the transaction to check its
selector, one extra RPC call that `swap_and_wait` skips). A one-leg split routed through another contract cannot be detected
this way. It would decode as a plain swap, with the leg's gross output as
`amount_out`.

## Parameters

### tx_hash

- **Type:** `str`

Hash returned by any swap method.

## wait_for_split_swap

Wait until a [split swap](/python/router/swap#split-swaps) is mined and decode
every leg from the router's events.

```python
async def wait_for_split_swap(self, tx_hash: str) -> SplitSwapResult
```

```python
tx_hash = await router.swap_split(params)
result = await router.wait_for_split_swap(tx_hash)
```

**Returns** [`SplitSwapResult`](/python/types#splitswapresult). Each router
`Swapped` event becomes one [`SplitLeg`](/python/types#splitleg), in log order;
`FrontendFeeCharged`, when present, becomes `fee`. `amount_in` is the sum of
the legs' inputs. `amount_out` is the net output: the legs' gross output minus
`fee.amount`.

Raises if the transaction reverted or emitted no router `Swapped` event. It
raises an `InvalidInputError` if the legs disagree on sender, tokens or
recipient, or if the router emitted more than one `FrontendFeeCharged`. Either
means the transaction holds more than one swap.
