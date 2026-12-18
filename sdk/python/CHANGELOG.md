# Changelog

All notable changes to the Python SDK (`propamm`) are documented here.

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

- **`wait_for_swap` refuses split swaps** with an `InvalidInputError` that
  points to `wait_for_split_swap`, using only the router's logs in order. It
  refuses a receipt with more than one router `Swapped` event (a split, or
  several swaps in one transaction), and one whose `FrontendFeeCharged`
  follows its `Swapped`. That second case is a one-leg split with a fee; a
  regular fee swap charges its fee first. Previously it reported the first
  leg as the whole swap, and a one-leg fee split's gross amount as
  `amount_out`. It also raises an `InvalidInputError` on a receipt with more
  than one router `FrontendFeeCharged` event. A one-leg split without a fee
  still decodes as a regular swap. A one-leg split whose fee rounds to zero
  emits no fee event and decodes as a regular swap too; with an output token
  that takes a cut on transfer, its `amount_out` is what reached the router,
  which can exceed what the recipient got.
- **Router events decode strictly** in `wait_for_swap`, `wait_for_split_swap`
  and `quote_split`. A router `Swapped` or `FrontendFeeCharged` log whose
  topic count or data is not exactly the event's ABI encoding (for example a
  trailing data word or an extra topic) raises a `ClientError`. `wait_for_swap`
  used to decode a log with a trailing data word as if it were well formed,
  and to skip one with an extra topic silently.

### Added

- `BLOCKZEN` and `BLAZAR` venue constants in `common.pamms`, plus their `blockzen`
  and `blazar` entries in `PAMMS`. The router
  whitelisted both on 2026-12-15.
- **Split (multi-leg) swaps.** `PropAmmRouter.swap_split(params, opts=None)`
  sends `swapSplitV1`, or `swapSplitWithFeeV1` when
  `SplitSwapOptions.frontend_fee` is set. The router plans the split on-chain
  across the whole whitelist: up to `MAX_LEGS` propAMM legs plus one Uniswap V3
  remainder leg. `SplitSwapOptions` has only `frontend_fee` and `gas_limit`
  (no `venues`).
- `wait_for_split_swap(tx_hash)` and `swap_split_and_wait(params, opts=None)`
  return a `SplitSwapResult`. It holds every leg as a `SplitLeg`
  (`venue`, `amount_in`, gross `amount_out`) in execution order, plus
  `amount_in` (sum of the legs), `amount_out` (the legs' output minus the fee,
  as emitted) and `fee` as a `FeeCharged`. For a fee split whose output token
  takes a cut on transfer, the recipient receives less than `amount_out`.
  It raises unless the router's events are one split: the legs must agree on
  sender, tokens and recipient, and at most one `FrontendFeeCharged` may
  follow them. It expects a transaction that executed exactly one split:
  several router swaps by the same sender for the same pair and recipient in
  one transaction cannot be separated and are reported as one.
- `quote_split(token_in, token_out, amount_in, opts=None)` quotes a split by
  simulating it with `eth_simulateV1`. It approves the router (ERC-20 input),
  then swaps from `SplitQuoteOptions.account`, which defaults to the signer and
  must hold `amount_in`. The simulation uses the same Titan state and block
  overrides as `quote`, on top of the parent of the overrides' block. It
  returns a `SplitQuote` (`amount_out`, `legs`, `gas_used`, `block_number`);
  `amount_out` is the swap's return value.
  - Reverts surface as the router's named `RevertError`. A failing or `false`
    approval raises a `RevertError` naming the step.
  - The result must be the requested trade: sender, tokens, recipient, total
    input, and the simulated block's number and timestamp. A fee event must
    appear exactly when a fee was requested and `floor(gross * bps / 10000)`
    is non-zero, carrying that amount of `token_out`, paid by the account to
    the fee recipient.
    The return value must equal the legs' output (minus the fee for an
    `ETH_SENTINEL` output), or be at most that for an ERC-20 output with a
    fee. Any mismatch, including router events that are not one split,
    raises a `ClientError`.
  - An RPC without `eth_simulateV1` raises a `ClientError` that says so.
  - While the router is paused, the simulated swap reverts with
    `EnforcedPause()`.
- `ContractClient.simulate(calls, *, sender, ...)`, which runs one
  `eth_simulateV1` block and returns a `SimulatedBlock` (its `number`,
  `timestamp` and a `SimulatedCall` per call). It raises a `ClientError` when
  the node reports a block number or timestamp other than the overridden one.
- `is_split_available()` and `max_split_venues()` views.
- `gas_limit_for_split(opts=None)`, plus `swapSplitV1` (7,400,000) and
  `swapSplitWithFeeV1` (7,500,000) in `GAS_LIMIT_BY_FUNCTION`. They cover
  USDC↔WETH splits up to about $1M against the 14-venue whitelist; larger
  orders need an explicit `gas_limit`, and a split above EIP-7825's
  16,777,216-gas transaction cap cannot execute.

## [1.12.1] - 2026-12-02

### Fixed

- **Raised the default swap gas limits (`GAS_LIMIT_BY_FUNCTION`).** The previous limits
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
  the higher limit times the max fee per gas. Pass `SwapOptions.gas_limit` to
  override per call.

## [1.12.0] - 2026-12-01

### Added

- `JOLT` venue constant in `common.pamms`, plus its `jolt` entry in `PAMMS`.

## [1.11.0] - 2026-11-17

### Changed

- **`FERMI` (and `PAMMS`'s `fermi` entry) now points at
  `0xF6d5b2FefeC7B420d9990b95790ADFD3D4c4F977`**, Fermi's upgraded contract.
  The previous address was `0x5979458912F80B96d30D4220af8E2e4925A33320`. Code
  that hardcoded the old address must be updated.

## [1.10.0] - 2026-11-05

### Added

- `KALIBER` and `WILBRR` venue constants in `common.pamms`, plus their
  `kaliber` and `wilbrr` entries in `PAMMS`.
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

- `PropAmmRouter.get_quotes`: every whitelisted venue that actually prices
  a pair, best output first. Quotes each venue on its own so a venue that
  cannot serve the pair reverts rather than falling back to Uniswap, and
  drops reverting and zero quotes. The result is the venue list for a
  venue-restricted swap, which skips the on-chain requote of every venue
  that cannot fill.

## [1.7.1] - 2026-10-19

### Changed

- `decimals` values on `PriceLevels`, `PriceLevelsRpcSource` and
  `PriceLevelsWsSource` must be integers from 0 to 255; anything else raises
  `PricesError` when the source is built. A book whose decimals in the table
  passed to `parse_price_levels_message` aren't valid is skipped.

### Removed

- **The `eth_rpc_url` keyword argument** on `PriceLevels`,
  `PriceLevelsRpcSource` and `PriceLevelsWsSource`. A single failed
  `decimals()` read skipped that token's books for the source's lifetime, and
  timeouts escaped as raw exceptions. Pass the decimals of tokens missing from
  `TOKEN_DECIMALS` with `decimals` instead; code that passed `eth_rpc_url` must
  drop it.

### Fixed

- A v2 price rung whose amounts don't fit a uint256 is dropped, instead of
  raising `decimal.InvalidOperation` (past 100 digits) or being returned. So is
  a rung whose input rounds to zero base units, which read as a free fill.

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
  (`QUOTE_ADDRESS_VENUES` in `common.pamms` maps Kipseli's and Metric's
  publishing addresses), and a book quoting a token without known decimals is
  skipped.
- `PriceLevel.variant` is now `PriceVariant | None` (default `None`): the v2 feed doesn't say whether a rung was simulated or
  interpolated, so it is only set for v1 payloads.
- `to_state_override`'s `pamms` argument now also matches an entry whose priced addresses or mapped router
  venue include the listed address, so `METRIC` selects both of Metric's
  entries and `KIPSELI` selects Kipseli's.

### Added

- `TOKEN_DECIMALS` in `common.tokens`: decimals of the tokens Titan's price
  levels quote today, read from each token's `decimals()`.
- `decimals` and `eth_rpc_url` keyword arguments on `PriceLevels`, `PriceLevelsRpcSource` and `PriceLevelsWsSource`: extra decimals, and an Ethereum RPC URL to read the
  `decimals()` of any other token once and cache it.
- `OverridesSnapshot.priced_addresses`: the addresses priced from each entry, from the v2 payload.
- `parse_price_levels_message` takes an optional decimals table.
- `QUOTE_ADDRESS_VENUES` in `common.pamms`.

## [1.6.0] - 2026-10-15

### Added

- `GOLIATH` venue constant in `common.pamms`, plus its `goliath` entry in
  `PAMMS`.

### Changed

- **`METRIC` now points at `0x99Ab7c1C5eab47801F7937075998527a550fbA8a`**,
  Metric's new adapter over its own pool factory, whitelisted on 2026-10-15.
  The previous address is no longer whitelisted on the router, so naming it in
  `venues` selected nothing. Code that hardcoded the old address must be
  updated.

## [1.5.0] - 2026-10-08

### Added

- `STELAXIS` venue constant in `common.pamms`, plus its `stelaxis` entry in
  `PAMMS`.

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

- `EL_ZORRO` venue constant in `common.pamms`, plus its `elzorro` entry in
  `PAMMS`.

### Removed

- `TokenOutBalanceDecreased` from the bundled router ABI. The router stopped
  reverting with it when the bespoke Bebop adapter was removed, so it is no
  longer part of the compiled ABI and no longer decodes from a revert.
  ([#67](https://github.com/lambdaclass/propamm-router-contracts/pull/67))

## [1.2.0] - 2026-08-28

### Added

- `TEMPEST`, `TAURUSFI` and `METRIC` venue constants in `common.pamms`, plus
  their `tempest` / `taurusfi` / `metric` entries in `PAMMS`.

### Changed

- **`BEBOP` now points at `0xB09AaA5614916d7AEb59C295C52c92ca82aDdD76`**, the
  current Bebop deployment. Code that hardcoded the previous Bebop address must
  be updated.

### Removed

- `_LEGACY_BEBOP_LOWER` and the legacy-Bebop handling in `to_state_override`.
  The superseded Bebop deployments are no longer whitelisted on the router, so
  they can be neither quoted nor dispatched and need no price neutralization;
  `bebop_default` now zeroes only the current `BEBOP` slot when a snapshot
  omits it.

## [1.1.3] - 2026-07-01

### Added

- The `swap` and `swap_and_wait` functions now attach a hardcoded per-function gas limit and
  skip gas estimation, which can under-shoot when execution takes a heavier
  branch than it simulated. Override the gas limit per call with the new
  `SwapOptions.gas_limit`.

## [1.1.2] - 2026-06-25

### Fixed

- State-override quotes now pin the simulated `block.timestamp` to the beacon
  slot's canonical block time (`genesis + slot*12`) instead of the frame's emit
  time, falling back to the emit time when no slot is present. Venues validate
  `block.timestamp` against the state they pushed, which is keyed to the slot.
  ([#63](https://github.com/lambdaclass/propamm-router-contracts/pull/63))

## [1.1.1] - 2026-06-24

### Added

- Price levels: subscribe to maker price-level updates and apply them to quotes
  via `PriceLevelsWsSource` (WebSocket) or `PriceLevelsRpcSource` (RPC), plus
  the `PriceLevels` container and related utilities.
  ([#53](https://github.com/lambdaclass/propamm-router-contracts/pull/53))
- Optional RPC URL argument on the client constructor.
  ([#53](https://github.com/lambdaclass/propamm-router-contracts/pull/53))

## [1.0.0] - 2026-06-19

### Added

- Initial release. Core surface for interacting with the `PropAMMRouter`:
  - Router actions: `quote`, `swap`, `wait_for_swap`, `approve`, `allowance`,
    and view helpers.
  - State overrides: apply fresh pAMM state to quotes via `OverridesWsSource`
    (WebSocket) or `OverridesRpcSource` (RPC), plus utilities.
  - Shared helpers and types.
