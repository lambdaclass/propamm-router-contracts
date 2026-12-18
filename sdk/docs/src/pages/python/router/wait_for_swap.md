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
[`wait_for_split_swap`](#wait-for-split-swap) instead of being misreported.
The check reads only the router's logs, in order, so it works however the
swap was called (directly or through another contract):

- More than one router `Swapped` event: a split, or several separate swaps in
  one transaction (such as an aggregator's multi-hop route).
- A `FrontendFeeCharged` after the `Swapped`: a one-leg split with a fee. A
  regular fee swap charges its fee before emitting `Swapped` with the net
  amount, while a split emits gross `Swapped` legs and charges the fee last.

A one-leg split without a fee decodes as a regular swap, and so does one sent
with a fee that rounds to zero, since the router then emits no
`FrontendFeeCharged`. Its `amount_out` is the leg's output as it reached the
router: with an output token that takes a cut on transfer, that can exceed what
the recipient got.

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
the legs' inputs. `amount_out` is the legs' gross output minus `fee.amount`, as
emitted. For a fee split whose output token takes a cut on transfer, the
recipient receives less: the router measures that amount but does not emit it.

Raises if the transaction reverted or emitted no router `Swapped` event. It
raises an `InvalidInputError` when the router's events are not one split: legs
that disagree on sender, tokens or recipient, a `FrontendFeeCharged` before a
`Swapped` (a regular fee swap, or several swaps), or more than one
`FrontendFeeCharged`.

`wait_for_split_swap` expects a transaction that executed exactly one split.
Several router swaps by the same sender for the same pair and recipient in one
transaction (for example, batched by a wallet contract) cannot be separated
and are reported as one split with all their legs.
