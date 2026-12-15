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

Fails if the transaction reverted or emitted no `Swapped` event. Also fails
for a split swap, pointing to [`wait_for_split_swap`](#wait-for-split-swap):
a transaction that calls the router's `swapSplitV1` / `swapSplitWithFeeV1`
directly, or one whose receipt carries more than one router `Swapped` event.
To check the first, it also fetches the transaction (one extra RPC call;
`swap_and_wait` skips it, since it knows which function it sent).

A split sent through another contract (e.g. an aggregator) is only caught by
the second check. A one-leg split routed that way looks like a regular swap,
and with a frontend fee its decoded `amount_out` is the **gross** leg output,
since split legs emit gross amounts while regular swaps emit net ones. Decode
splits with `wait_for_split_swap`.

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
`amount_out` is the net amount delivered (the legs' gross outputs minus
`fee.amount`).

Fails if the transaction reverted or emitted no `Swapped` event, or if the
legs disagree on sender, tokens or recipient.
