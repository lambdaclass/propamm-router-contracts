# wait_for_swap

Wait until a swap transaction is mined and decode its outcome from the
router's `Swapped` (and, when present, `FrontendFeeCharged`) events.

```rust
pub async fn wait_for_swap(&self, hash: H256) -> Result<SwapResult>
```

## Usage

```rust
let hash = router.swap(&params).await?;
let result: SwapResult = router.wait_for_swap(hash).await?;
```

## Returns

[`Result<SwapResult>`](/rust/types#swapresult)

The decoded swap outcome.

Fails if the transaction reverted or emitted no `Swapped` event, or if a
router event's topics or data do not match the event's shape. Also fails for
a split swap, pointing to [`wait_for_split_swap`](#wait-for-split-swap): a
receipt with more than one router `Swapped` event, or with a router
`FrontendFeeCharged` event **after** the `Swapped` one. Regular fee swaps
charge the fee first and emit the net amount; a split emits gross leg amounts
and charges the fee last. The check reads only the receipt's logs, so it holds
whether the split was sent to the router directly or through another contract.

A one-leg split without a fee decodes as a regular swap, and correctly so: its
`Swapped` amounts are what the recipient received.

## Parameters

### hash

- **Type:** `H256`

Hash returned by any swap method.

## wait_for_split_swap

Wait until a [split swap](/rust/router/swap#split-swaps) is mined and decode
every leg from the router's `Swapped` events, in execution order, plus
`FrontendFeeCharged` when present. Logs from other addresses are ignored.

```rust
pub async fn wait_for_split_swap(&self, hash: H256) -> Result<SplitSwapResult>
```

```rust
let hash = router.swap_split(&params).await?;
let result: SplitSwapResult = router.wait_for_split_swap(hash).await?;
```

Returns [`Result<SplitSwapResult>`](/rust/types#splitswapresult):
`amount_out` is the legs' gross outputs minus `fee.amount`, as emitted. For a
fee split whose output token takes a cut on transfer, the recipient receives
less: the router measures that amount but does not emit it.

Fails if the transaction reverted or emitted no `Swapped` event, if a router
`FrontendFeeCharged` event comes before a `Swapped` one (a regular fee swap,
or several swaps), if more than one fee was charged, or if the legs disagree
on sender, tokens or recipient. It expects exactly one split: a transaction
carrying several fee-less splits (e.g. batched by a wallet contract) cannot be
told apart from one split, and decodes as one.
