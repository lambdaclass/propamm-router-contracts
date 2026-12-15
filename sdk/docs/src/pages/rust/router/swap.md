# swap

Swap through the best-quoting venue (across all whitelisted venues by default, or restricted to a subset of selected venues); falls back to Uniswap V3 if the chosen venue fails to fill. Returns the transaction hash — pair with [`wait_for_swap`](/rust/router/wait_for_swap), or use `swap_and_wait` to do both in one call.

```rust
pub async fn swap(&self, params: &SwapParams) -> Result<H256>
pub async fn swap_with(&self, params: &SwapParams, opts: &SwapOptions) -> Result<H256>
pub async fn swap_and_wait(&self, params: &SwapParams) -> Result<SwapResult>
pub async fn swap_and_wait_with(&self, params: &SwapParams, opts: &SwapOptions) -> Result<SwapResult>
```

## Usage

::: code-group

```rust [example.rs]
use propamm::common::helpers::{apply_slippage, deadline_in, parse_ether};
use propamm::common::tokens::{ETH_SENTINEL, USDC};
use propamm::router::SwapParams;

let amount_in = parse_ether("1")?;
let quote = router.quote(ETH_SENTINEL, USDC, amount_in).await?;

let hash = router
    .swap(&SwapParams {
        token_in: ETH_SENTINEL,
        token_out: USDC,
        amount_in,
        amount_out_min: apply_slippage(quote.amount_out, 50)?,
        recipient: me,
        deadline: deadline_in(300),
    })
    .await?;
```

```rust [setup.rs]
use propamm::common::helpers::parse_address;
use propamm::{ContractClient, PropAmmRouter};

let client = ContractClient::connect_with_signer("https://...", "0x...")?;
let me = client.signer_address().unwrap();
let router = PropAmmRouter::new(client, parse_address("0x...")?);
```

:::

## Returns

`Result<H256>`

The transaction hash. Requires a signing client
(`ContractClient::connect_with_signer`).

## swap_with

Same, plus [`opts: &SwapOptions`](/rust/types#swapoptions) — restrict the
venues and/or charge a frontend fee.

`venues` restricts the swap: a single entry executes through that venue
directly (failing `UnknownVenue` on a non-venue address), several re-quote
on-chain and fill via the best of them. Must be non-empty when present;
`None` swaps through the best-quoting venue overall.

```rust
use propamm::common::pamms::KIPSELI;
use propamm::router::SwapOptions;

let opts = SwapOptions {
    venues: Some(vec![KIPSELI]), // exactly this venue
    ..Default::default()
};
let hash = router.swap_with(&params, &opts).await?;
```

`frontend_fee` skims a fee from the output token, paid to its `recipient`.
`bps` must be in `[1, MAX_FEE_BPS]` (100 = 1%) — validated before sending.
With a fee, `amount_out_min` is the **net** minimum the recipient must
receive after the fee, and the decoded result's `fee` field (via
[`wait_for_swap`](/rust/router/wait_for_swap)) carries the charged amount
and recipient.

```rust
use propamm::router::{FrontendFee, SwapOptions};

let opts = SwapOptions {
    frontend_fee: Some(FrontendFee { bps: 25, recipient: fee_recipient }), // 0.25%
    ..Default::default()
};
let hash = router.swap_with(&params, &opts).await?;
```

`gas_limit` sets an explicit transaction gas limit, overriding the per-function
default described below.

```rust
use propamm::router::SwapOptions;

let opts = SwapOptions { gas_limit: Some(5_000_000), ..Default::default() };
let hash = router.swap_with(&params, &opts).await?;
```

## Gas limits

Swaps attach a **hardcoded per-function gas limit** and skip node gas
estimation. Estimation runs against the current state, but the swap can take a
heavier branch when it executes, so an estimate can under-shoot and the
transaction runs out of gas. The hardcoded limits are a worst-case bound plus
headroom, tiered by how much quoting each entrypoint does on-chain (a single
named venue is cheapest; the all-venues requote is highest):

| Venues | Without fee | With fee |
|---|---:|---:|
| all (no `venues`) | 4,500,000 | 4,700,000 |
| several | 4,500,000 | 4,700,000 |
| one | 2,100,000 | 2,200,000 |
| split (`swap_split`) | 7,400,000 | 7,500,000 |

The bound covers every whitelisted venue's costliest quote, the costliest
execution path (a venue under-fills and the Uniswap fallback runs), and the fee
skim. A transaction is only charged for the gas it uses, but the sender's
balance must cover the limit times the max fee per gas.

The split row is not such a bound: split planning gas grows with the order
size and with the whitelist, so no fixed limit covers every order. The
defaults were sampled on USDC↔WETH splits against the live 14-venue whitelist
and cover orders up to about $1M (the most a $1M split needed was about 6.3M
gas). $2.5M splits needed 7.7M–23.2M (median 10.4M). For larger orders set
`SplitSwapOptions::gas_limit`, but EIP-7825 caps a transaction at 16,777,216
gas, so a split that needs more cannot execute at all: size the order down or
use `swap`. In those runs, a split given less gas than it needed reverted
rather than filling differently.

Pass [`SwapOptions.gas_limit`](/rust/types#swapoptions) to override the default
for a call.

## swap_and_wait

Same parameters; additionally waits for the receipt and decodes the outcome.
Returns [`SwapResult`](/rust/router/wait_for_swap#returns) —
`swap_and_wait_with` is the options-taking twin.

```rust
let result: SwapResult = router.swap_and_wait(&params).await?;
```

## Parameters

### params

- **Type:** [`&SwapParams`](/rust/types#swapparams)

The parameters shared by every swap entrypoint — see the type for
field-by-field docs. Derive `amount_out_min` from a quote with
`apply_slippage`, and `deadline` with `deadline_in`.

```rust
let params = SwapParams {
    // ...
    amount_out_min: apply_slippage(quote.amount_out, 50)?, // quote - 0.5%
};
```

## Split swaps

`swap_split` splits one exact-input swap across the whitelisted venues instead
of routing it through the single best one. The router plans the split
**on-chain** in the same transaction: it probes every whitelisted venue,
places up to `MAX_LEGS` (5) propAMM legs, and sends any remainder, plus the
input of any leg that fails at execution, to Uniswap V3 as one coalesced
leg. It takes the same [`SwapParams`](/rust/types#swapparams) as `swap` and
returns the transaction hash; `swap_split_and_wait` also waits and decodes
the legs.

```rust
pub async fn swap_split(&self, params: &SwapParams) -> Result<H256>
pub async fn swap_split_with(&self, params: &SwapParams, opts: &SplitSwapOptions) -> Result<H256>
pub async fn swap_split_and_wait(&self, params: &SwapParams) -> Result<SplitSwapResult>
pub async fn swap_split_and_wait_with(&self, params: &SwapParams, opts: &SplitSwapOptions) -> Result<SplitSwapResult>
pub async fn wait_for_split_swap(&self, hash: H256) -> Result<SplitSwapResult>
```

```rust
use propamm::Error;
use propamm::common::helpers::{apply_slippage, deadline_in, parse_units};
use propamm::common::tokens::{USDC, WETH};
use propamm::router::SwapParams;

let amount_in = parse_units("50000", 6)?;
let quote = router.quote_split(USDC, WETH, amount_in).await?; // simulates from the signer

let approval = router.approve(USDC, amount_in).await?;
let receipt = router.client().wait_for_transaction(approval).await?;
if !receipt.receipt.status {
    return Err(Error::TransactionReverted { hash: approval, receipt: Box::new(receipt) });
}
let result = router
    .swap_split_and_wait(&SwapParams {
        token_in: USDC,
        token_out: WETH,
        amount_in,
        amount_out_min: apply_slippage(quote.amount_out, 30)?, // set it tight, see below
        recipient: me,
        deadline: deadline_in(300),
    })
    .await?;
for leg in &result.legs {
    println!("{:#x}: {} -> {}", leg.venue, leg.amount_in, leg.amount_out);
}
```

[`SplitSwapOptions`](/rust/types#splitswapoptions) has only `frontend_fee`
and `gas_limit`; there is no `venues` option, since a split always plans over
the whole whitelist. With `frontend_fee` set the call goes through
`swapSplitWithFeeV1`, and `amount_out_min` is the **net** minimum after the
fee.

### Legs and fees

The router emits one `Swapped` event per executed leg, in execution order,
with the Uniswap remainder last (its `venue` is
[`fallback_swap_router()`](/rust/router/views#fallback-swap-router)).
[`wait_for_split_swap`](/rust/router/wait_for_swap#wait-for-split-swap)
decodes them into [`SplitSwapResult`](/rust/types#splitswapresult):

- `legs[i].amount_out` is the leg's **gross** output, as emitted.
- `amount_out` is the sum of the legs' outputs minus `fee.amount` (`fee`
  comes from `FrontendFeeCharged`), as emitted. For a fee split whose output
  token takes a cut on transfer, `recipient` receives less: the router
  measures that amount but does not emit it.
- `amount_in` is the sum of the legs' inputs, which equals the swapped input.

### Set `amount_out_min` tight

The plan is recomputed at execution, so the executed legs can differ from a
[`quote_split`](/rust/router/quote#quote-split) simulation. A leg that fails
at execution has its input absorbed into the Uniswap remainder, which is
floored only by the aggregate shortfall against `amount_out_min`. That
shortfall is zero whenever the legs that filled already clear
`amount_out_min`, so the merged slice is exposed to MEV in the common case.
`amount_out_min` is the only protection: derive it from a fresh quote with a
small slippage.

### Availability

Split swaps revert `TooManyVenues` once the whitelist grows past the router's
[`max_split_venues()`](/rust/router/views#max-split-venues). Check
[`is_split_available()`](/rust/router/views#is-split-available) first:

```rust
if !router.is_split_available().await? {
    // fall back to router.swap(...)
}
```

### Gas

Split swaps attach the `swapSplitV1` / `swapSplitWithFeeV1` gas limits from
the [table above](#gas-limits). Set
[`SplitSwapOptions::gas_limit`](/rust/types#splitswapoptions) to override it
for a call.
