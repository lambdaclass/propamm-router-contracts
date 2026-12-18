# Changelog

All notable changes to the Rust SDK (`propamm`) are documented here.

## [1.13.0] - 2026-12-18

### Changed

- **`EL_ZORRO` (and `PAMMS`'s `elzorro` entry) now points at
  `0x79D282a9e14a9ed1F30F458f9529822448d09B01`**, El Zorro's new contract. The
  previous address, `0xCF211B4dD0D2be5C173Ea57Bcf938FC61d1d3bd3`, left the
  router's whitelist on 2026-12-11.
- **`WILBRR` (and `PAMMS`'s `wilbrr` entry) now points at
  `0x5f4Ae506d1Ae7531544D7F6c6548aD598176C685`**, Wilbrr's new contract. The
  previous address, `0x6E27bB694393840e253262361B79187d4899e9CF`, left the
  router's whitelist on 2026-12-04.

The router no longer accepts either previous address: `swapViaVenueV1` and
`quoteVenueV1` revert `UnknownVenue` on it, and the selected-venue functions
skip it. Code that hardcoded the old addresses must be updated.

- `wait_for_swap` now rejects split swaps, pointing to `wait_for_split_swap`,
  instead of reporting the first leg as the whole swap: it fails with
  `Error::InvalidInput` when the receipt carries more than one router
  `Swapped` event, or a router `FrontendFeeCharged` event after the `Swapped`
  one (regular fee swaps charge first, splits last). The check reads only the
  receipt's logs, so it holds however the split was reached. A one-leg split
  without a fee still decodes, correctly, as a regular swap. A one-leg split
  whose fee rounds to zero emits no fee event and decodes as a regular swap
  too; with an output token that takes a cut on transfer, its `amount_out` is
  what reached the router, which can exceed what the recipient got. It also
  fails on a receipt with more than one router `FrontendFeeCharged` event, or
  on a router event whose topics or data do not match the event's shape.

### Added

- `BLOCKZEN` and `BLAZAR` venue constants in `common::pamms`, plus their `blockzen`
  and `blazar` entries in `PAMMS` (whose length goes from 12 to 14). The router
  whitelisted both on 2026-12-15.
- **Split swaps.** `PropAmmRouter::swap_split` / `swap_split_with` /
  `swap_split_and_wait` / `swap_split_and_wait_with` send `swapSplitV1` (or
  `swapSplitWithFeeV1` when `SplitSwapOptions::frontend_fee` is set), which
  plans the split on-chain over the whole whitelist: up to `MAX_LEGS` (5)
  propAMM legs plus one coalesced Uniswap V3 leg for the remainder.
  `wait_for_split_swap` decodes every router `Swapped` event into
  `SplitSwapResult::legs` (gross per-leg amounts, execution order) and reports
  `amount_out` as the legs' sum minus the frontend fee, as emitted (a fee
  split whose output token takes a cut on transfer delivers less). It fails
  when a fee is charged before a `Swapped` event, more than once, or when the
  legs disagree on sender, tokens or recipient. Several router swaps by the
  same sender for the same pair and recipient in one transaction cannot be
  separated and are reported as one.
- `PropAmmRouter::quote_split` / `quote_split_with`, which simulate a split
  swap with `eth_simulateV1` under the same state and block overrides `quote`
  uses and return `SplitQuote` (the swap's return value as `amount_out`, legs,
  `gas_used`, the simulated `block_number`). With overrides the simulation
  builds on the parent of the snapshot's block, otherwise on `latest`. The
  simulated account must hold `amount_in` of `token_in`; RPCs without
  `eth_simulateV1` fail with a specific error. The quote fails unless every
  simulated call succeeded (a failed or `false` approval names its step) and
  the simulation is the requested trade: legs from and to the account, the
  requested tokens, legs summing to `amount_in`; a fee event exactly when a
  fee was requested and does not floor to zero, to its recipient, in
  `token_out`, paid by the account, for `floor(sum of leg outputs × bps /
  10,000)`; a return value equal to the legs' net output (only bounded by it
  for a fee split into an ERC-20, which returns the measured delta); and,
  with overrides, the snapshot's block number and timestamp. While the
  router is paused it fails with `EnforcedPause()`.
- `is_split_available()` and `max_split_venues()` views.
- `swapSplitV1: 7,400,000` and `swapSplitWithFeeV1: 7,500,000` default gas
  limits. They cover USDC↔WETH splits up to about $1M over the 14-venue
  whitelist; larger orders need an explicit `gas_limit`, and EIP-7825 caps a
  transaction at 16,777,216 gas.
- Types `SplitSwapOptions`, `SplitSwapResult`, `SplitLeg`, `SplitQuote` and
  `SplitQuoteOptions` in `propamm::router`.
- `examples/quote_split.rs`.

## [1.12.1] - 2026-12-02

### Fixed

- **Raised the default swap gas limits (`gas_limit_for`).** The previous limits
  predated the current 12-venue whitelist and Metric's adapter, and swaps sent
  with them ran out of gas: every all-venue swap (`swapV1`,
  `swapViaSelectedVenuesV1` and their `WithFee` twins) needs more than 700,000
  gas, and a single-venue swap through Metric needs up to ~1.3M. New values:

  | Function                                          |     Old |       New |
  | ------------------------------------------------- | ------: | --------: |
  | `swapV1`, `swapViaSelectedVenuesV1`               | 700,000 | 4,500,000 |
  | `swapWithFeeV1`, `swapViaSelectedVenuesWithFeeV1` | 750,000 | 4,700,000 |
  | `swapViaVenueV1`                                  | 500,000 | 2,100,000 |
  | `swapViaVenueWithFeeV1`                           | 550,000 | 2,200,000 |

  Only gas actually used is charged, but the sender's balance must now cover
  the higher limit times the max fee per gas. Set `SwapOptions::gas_limit` to
  override per call.

## [1.12.0] - 2026-12-01

### Added

- `JOLT` venue constant in `common::pamms`, plus its `jolt` entry in `PAMMS`
  (whose length goes from 11 to 12).

## [1.11.0] - 2026-11-17

### Changed

- **`FERMI` (and `PAMMS`'s `fermi` entry) now points at
  `0xF6d5b2FefeC7B420d9990b95790ADFD3D4c4F977`**, Fermi's upgraded contract.
  The previous address was `0x5979458912F80B96d30D4220af8E2e4925A33320`. Code
  that hardcoded the old address must be updated.

## [1.10.0] - 2026-11-05

### Added

- `KALIBER` and `WILBRR` venue constants in `common::pamms`, plus their
  `kaliber` and `wilbrr` entries in `PAMMS` (whose length goes from 9 to 11).
- Kaliber's Titan quote address, `0x32b569ac897a034f6ec292531e8ef81a9b4ed9ef`,
  in `QUOTE_ADDRESS_VENUES`.
- Metric's two newer Titan quote addresses,
  `0x810a649974f21bb6d3b2e781597edbdaabe82228` and
  `0x38e6f145586043a030d02f1aa32eb55c65183a1d`, in `QUOTE_ADDRESS_VENUES`.

## [1.9.0] - 2026-10-23

### Changed

- **`TAURUSFI` now points at `0x20861433D9119B866EEB398cb1ad46652A3cF953`**,
  TaurusFi's new contract. The previous address,
  `0x3ce2672Aa806138585920421406Bf0dEcB8130Cb`, no longer receives price
  updates, so quoting it reverts with `StaleUpdate()`. Code that hardcoded the
  old address must be updated.

## [1.8.0] - 2026-10-22

### Added

- `PropAmmRouter::get_quotes` / `get_quotes_with`: every whitelisted venue
  that actually prices a pair, best output first. Quotes each venue on its
  own so a venue that cannot serve the pair reverts rather than falling back
  to Uniswap, and drops reverting and zero quotes. The result is the venue
  list for a venue-restricted swap, which skips the on-chain requote of
  every venue that cannot fill.

## [1.7.1] - 2026-10-19

### Changed

- **`with_decimals` no longer takes an Ethereum RPC URL**: it is now
  `with_decimals(decimals)` on `PriceLevelsRpcSource` and
  `PriceLevelsWsSource`. A single failed `decimals()` read skipped that token's
  books for the source's lifetime, and the read had no timeout. Callers that
  passed `None` drop the argument; callers that passed `Some(url)` pass the
  decimals of the tokens they need instead.

### Fixed

- A v2 price rung whose amounts overflow a `U256` is dropped, instead of
  panicking the parse (and, for `PriceLevelsWsSource`, the stream's handler
  task). So is a rung whose input rounds to zero base units, which read as a
  free fill.

## [1.7.0] - 2026-10-16

### Changed

- **Titan's v2 pAMM feeds are the default.** Titan deprecated
  `/ws/pamm_quote_stream` and `/ws/pamm_price_levels` (they may stop after
  2026-10-23). `OverridesWsSource` now defaults to
  `wss://eu.data.titanbuilder.xyz/ws/pamm_quote_stream_v2` and `PriceLevelsWsSource` to
  `wss://eu.data.titanbuilder.xyz/ws/pamm_price_levels_v2`; `OverridesRpcSource` calls
  `titan_getPammVenues` and `PriceLevelsRpcSource` calls `titan_getPammBooks` instead of
  the undocumented `titan_getPammStateOverrides` / `titan_getPammPriceLevels`.
  The default JSON-RPC URL is now `https://eu.data.titanbuilder.xyz/data`, the
  path Titan documents. Both parsers still accept the v1 payloads.
- **v2 price levels are rebuilt into the same base-unit order books.** The v2
  feed sends one book per maker and pair with float `price`/`cumVolume` bids
  and asks; each side becomes a `token_in -> token_out` order book of base-unit
  amounts, as before. Titan's floats can leave an amount a few base units off
  the exact simulated value. Books are filed under the router venue address
  (`QUOTE_ADDRESS_VENUES` in `common::pamms` maps Kipseli's and Metric's
  publishing addresses), and a book quoting a token without known decimals is
  skipped.
- `PriceLevel::variant` is now `Option<PriceVariant>`: the v2 feed doesn't say whether a rung was simulated or
  interpolated, so it is only set for v1 payloads.
- `ToStateOverrideOptions::pamms` now also matches an entry whose priced addresses or mapped router
  venue include the listed address, so `METRIC` selects both of Metric's
  entries and `KIPSELI` selects Kipseli's.

### Added

- `TOKEN_DECIMALS` in `common::tokens`: decimals of the tokens Titan's price
  levels quote today, read from each token's `decimals()`.
- `with_decimals(decimals, eth_rpc_url)` on `PriceLevelsRpcSource` and `PriceLevelsWsSource`: extra decimals, and an Ethereum RPC URL to read the
  `decimals()` of any other token once and cache it.
- `OverridesSnapshot::priced_addresses`: the addresses priced from each entry, from the v2 payload.
- `parse_price_levels_message_with` takes a decimals table.
- `QUOTE_ADDRESS_VENUES` in `common::pamms`.

## [1.6.0] - 2026-10-15

### Added

- `GOLIATH` venue constant in `common::pamms`, plus its `goliath` entry in
  `PAMMS` (whose length goes from 8 to 9).

### Changed

- **`METRIC` now points at `0x99Ab7c1C5eab47801F7937075998527a550fbA8a`**,
  Metric's new adapter over its own pool factory, whitelisted on 2026-10-15.
  The previous address is no longer whitelisted on the router, so naming it in
  `venues` selected nothing. Code that hardcoded the old address must be
  updated.

## [1.5.0] - 2026-10-08

### Added

- `STELAXIS` venue constant in `common::pamms`, plus its `stelaxis` entry in
  `PAMMS` (whose length goes from 7 to 8).

### Changed

- **`BEBOP` now points at `0xB09AAA8933626d7E4C48D65dAd2D77021CFBCA9a`** and
  **`TAURUSFI` at `0x3ce2672Aa806138585920421406Bf0dEcB8130Cb`**, the current
  deployments. The previous addresses are no longer whitelisted on the router,
  so naming them in `venues` selected nothing. Code that hardcoded either old
  address must be updated.
- The Bebop default slot that `to_state_override` zeroes now lands on the new
  `BEBOP` address, which is the key Titan serves Bebop's overrides under.

## [1.4.0] - 2026-09-16

### Changed

- **Titan moved the state-override and price-level endpoints to dedicated
  infrastructure.** Every default now points at `eu.data.titanbuilder.xyz`
  instead of `rpc.titanbuilder.xyz`:
  - `DEFAULT_OVERRIDES_RPC_URL` — `https://eu.data.titanbuilder.xyz`
  - `DEFAULT_OVERRIDES_WS_URL` — `wss://eu.data.titanbuilder.xyz/ws/pamm_quote_stream`
  - `DEFAULT_PRICE_LEVELS_RPC_URL` — `https://eu.data.titanbuilder.xyz`
  - `DEFAULT_PRICE_LEVELS_WS_URL` — `wss://eu.data.titanbuilder.xyz/ws/pamm_price_levels`

  Titan serves the same data from `eu.`, `ap.` and `us.` hosts; the old `rpc.`
  hosts still respond but are deprecated. Callers that pass an explicit URL are
  unaffected — update it to the matching `*.data.titanbuilder.xyz` host. Callers
  on the defaults outside the EU should now set the URL explicitly, since the
  previous non-regional default has no `data.` equivalent.

## [1.3.0] - 2026-09-07

### Added

- `EL_ZORRO` venue constant in `common::pamms`, plus its `elzorro` entry in
  `PAMMS` (whose length goes from 6 to 7).

### Removed

- `TokenOutBalanceDecreased()` from `ERROR_SIGNATURES`. The router stopped
  reverting with it when the bespoke Bebop adapter was removed, so the selector
  no longer decodes into a named error.
  ([#67](https://github.com/lambdaclass/propamm-router-contracts/pull/67))

## [1.2.0] - 2026-08-28

### Added

- `TEMPEST`, `TAURUSFI` and `METRIC` venue constants in `common::pamms`, plus
  their `tempest` / `taurusfi` / `metric` entries in `PAMMS` (whose length goes
  from 3 to 6).

### Changed

- **`BEBOP` now points at `0xB09AaA5614916d7AEb59C295C52c92ca82aDdD76`**, the
  current Bebop deployment. Code that hardcoded the previous Bebop address must
  be updated.

## [1.1.2] - 2026-07-01

### Added

- The `swap` and `swap_with` functions (and their `_and_wait` variants) now attach a hardcoded
  per-function gas limit and skip node gas estimation, which can under-shoot when
  execution takes a heavier branch than it simulated. Override the gas limit per
  call with the new `SwapOptions.gas_limit`.

## [1.1.1] - 2026-06-25

### Fixed

- State-override quotes now pin the simulated `block.timestamp` to the beacon
  slot's canonical block time (`genesis + slot*12`) instead of the frame's emit
  time, falling back to the emit time when no slot is present. Venues validate
  `block.timestamp` against the state they pushed, which is keyed to the slot.
  ([#62](https://github.com/lambdaclass/propamm-router-contracts/pull/62))

## [1.1.0] - 2026-06-24

### Added

- Price levels: subscribe to maker price-level updates and apply them to quotes
  via `PriceLevelsWsSource` (WebSocket) or `PriceLevelsRpcSource` (RPC), plus
  the `PriceLevels` container and related utilities.
  ([#52](https://github.com/lambdaclass/propamm-router-contracts/pull/52))

### Changed

- Updated `rex` / `ethrex` dependencies.
  ([#55](https://github.com/lambdaclass/propamm-router-contracts/pull/55))

## [1.0.0] - 2026-06-18

### Added

- Initial release. Core surface for interacting with the `PropAMMRouter`:
  - Router actions: `quote`, `swap`, `wait_for_swap`, `approve`, `allowance`,
    and view helpers.
  - State overrides: apply fresh pAMM state to quotes via `OverridesWsSource`
    (WebSocket) or `OverridesRpcSource` (RPC), plus utilities.
  - Shared helpers and types.
