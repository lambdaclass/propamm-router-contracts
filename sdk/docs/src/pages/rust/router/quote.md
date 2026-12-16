# quote

Best quote across all whitelisted venues and the Uniswap V3 fallback.

The router's quote functions are nonpayable on-chain, so the SDK calls them
through `eth_call` simulation — by default carrying the latest pAMM state
overrides plus their block number/timestamp, so venues quote fresh off-chain
liquidity.

```rust
pub async fn quote(&self, token_in: Address, token_out: Address, amount_in: U256) -> Result<Quote>
pub async fn quote_with(&self, token_in: Address, token_out: Address, amount_in: U256, opts: &QuoteOptions) -> Result<Quote>
```

## Usage

::: code-group

```rust [example.rs]
use propamm::common::helpers::parse_ether;
use propamm::common::tokens::{ETH_SENTINEL, USDC};

let quote: Quote = router.quote(ETH_SENTINEL, USDC, parse_ether("1")?).await?;
```

```rust [setup.rs]
use propamm::common::helpers::parse_address;
use propamm::{ContractClient, PropAmmRouter};

let client = ContractClient::connect("https://...")?;
let router = PropAmmRouter::new(client, parse_address("0x...")?);
```

:::

## Returns

[`Result<Quote>`](/rust/types#quote)

The best output amount and the venue that produced it; pin `venue` in a
follow-up [`swap_with`](/rust/router/swap) via `SwapOptions::venues`.

## Parameters

### token_in

- **Type:** `Address`

Token being sold, or `ETH_SENTINEL` for native ETH.

### token_out

- **Type:** `Address`

Token being bought, or `ETH_SENTINEL` for native ETH.

### amount_in

- **Type:** `U256`

Exact input amount, in atomic units.

## quote_with

Same, plus [`opts: &QuoteOptions`](/rust/types#quoteoptions):

```rust
use propamm::router::{QuoteOptions, QuoteOverrides};

let opts = QuoteOptions {
    overrides: QuoteOverrides::Skip,
    ..Default::default()
};
let stale = router.quote_with(ETH_SENTINEL, USDC, amount_in, &opts).await?;
```

`venues` restricts the quote: a single entry quotes that venue directly,
several pick the best among them (must be non-empty when present). When no
listed venue can be priced, the call does **not** fail: it falls back to
the Uniswap V3 quote and reports the fallback router as `venue`.

```rust
use propamm::common::pamms::{BEBOP, FERMI};

let opts = QuoteOptions {
    venues: Some(vec![FERMI, BEBOP]),
    ..Default::default()
};
let subset = router.quote_with(ETH_SENTINEL, USDC, amount_in, &opts).await?;
```

## quote_split

Quote a [split swap](/rust/router/swap#split-swaps). There is no on-chain
split quote, so the SDK **simulates** the swap with `eth_simulateV1` under the
same state and block overrides as `quote`. The simulated block runs
`approve(router, 0)`, `approve(router, amount_in)` and the split swap from
`opts.account`, with `amount_out_min = 0` and the account as recipient. ETH
input (`ETH_SENTINEL`) skips the approvals and attaches `amount_in` as
`value`.

::: info
We're working on a better solution: an on-chain split quote function in the
router. Until it ships, `quote_split` simulates the swap as described here.
:::

```rust
pub async fn quote_split(&self, token_in: Address, token_out: Address, amount_in: U256) -> Result<SplitQuote>
pub async fn quote_split_with(&self, token_in: Address, token_out: Address, amount_in: U256, opts: &SplitQuoteOptions) -> Result<SplitQuote>
```

```rust
use propamm::common::helpers::{parse_address, parse_units};
use propamm::common::tokens::{USDC, WETH};
use propamm::router::SplitQuoteOptions;

let opts = SplitQuoteOptions {
    account: Some(parse_address("0x...")?), // must hold 50,000 USDC
    ..Default::default()
};
let quote: SplitQuote = router
    .quote_split_with(USDC, WETH, parse_units("50000", 6)?, &opts)
    .await?;
```

A runnable version lives in `examples/quote_split.rs`
(`cargo run --example quote_split`).

### Requirements

- **The RPC must implement `eth_simulateV1`.** Not every node does; on one
  that doesn't, `quote_split` fails with `Error::Client` saying
  `this RPC does not support eth_simulateV1, which quote_split needs`.
- **The account must hold `amount_in` of `token_in`** (or the ETH). Nonce and
  gas-price checks are off (`validation: false`) and the simulation sets its
  own allowance, but the router still pulls the input. `account` defaults to
  the client's signer; without either, `quote_split` fails with
  `Error::InvalidInput`.
- **With overrides, the node must have the parent of the snapshot's block.**
  The simulation builds on that block (the state Titan computed its overrides
  against) and simulates the snapshot's block on top of it; without
  overrides it builds on `latest`. A node lagging behind Titan returns an
  error rather than a quote.

### Returns

[`Result<SplitQuote>`](/rust/types#splitquote)

- `amount_out`: the swap's return value, **net** of the fee when
  `frontend_fee` is set. Without a fee it is the sum of the legs' outputs, and
  with a fee into ETH it is that sum minus the fee. With a fee into an ERC-20,
  the router measures it as the recipient's balance change, so for an output
  token that takes a cut on transfer it is below the legs' outputs minus the
  fee.
- `legs`: the simulated legs in execution order, with gross outputs.
- `gas_used`: gas used by the simulated swap call.
- `block_number`: the simulated block's number as the node reported it, when
  overrides applied.

While the router is paused, `quote_split` fails with `EnforcedPause()`: unlike
`quote`, it simulates a swap entrypoint, and those are `whenNotPaused`.

When the simulated swap reverts, `quote_split` fails with the router's named
error (e.g. `TooManyVenues`, `ZeroAmount`) as `Error::Revert`, the same error
`quote` returns. A failed approval fails as `Error::Revert` naming the step
(`approve(router, 0)` or `approve(router, amount_in)`), as does an approval
returning `false`; an approval returning nothing (USDT) is accepted.

`quote_split` also checks that the node simulated the requested trade, and
fails with `Error::Abi` otherwise:

- one result per call sent;
- every leg from and to the account, with the requested `token_in` and
  `token_out`, and leg inputs summing to `amount_in`;
- a `FrontendFeeCharged` event exactly when `frontend_fee` is set, after
  every leg, to its recipient, in `token_out`, paid by the account, for
  `floor(sum of leg outputs × bps / 10,000)`; none when that floors to zero,
  as the router then skips the event;
- a return value equal to the legs' outputs minus the fee, or no larger than
  that for a fee split into an ERC-20;
- with overrides, a simulated block with the snapshot's number and timestamp.

The SDK trusts its RPC node's simulation output: these checks catch a
simulation of the wrong trade or block, but a node that returns
contradictory fields (e.g. a successful status alongside an error) is out of
scope.

### A simulation, not a commitment

The quote is one simulation at one block. The router re-plans the split when
the transaction executes, so the executed legs and output can differ.
`amount_out_min` is the only protection, so set it tight (see
[Set `amount_out_min` tight](/rust/router/swap#set-amount-out-min-tight)).

### opts

- **Type:** [`&SplitQuoteOptions`](/rust/types#splitquoteoptions)

`overrides` and `skip_bebop_default` work as in
[`QuoteOptions`](/rust/types#quoteoptions). `account` is the simulated sender.
`frontend_fee` simulates `swapSplitWithFeeV1`, so `amount_out` comes back net
of the fee.
