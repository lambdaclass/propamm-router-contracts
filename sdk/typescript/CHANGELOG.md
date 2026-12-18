# Changelog

All notable changes to the TypeScript SDK (`propamm`) are documented here.

## [1.14.0] - 2026-12-18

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

- `waitForSwap` now rejects router logs that are not one regular swap,
  instead of reporting the first leg of a split as the whole swap: it throws
  on more than one router `Swapped` event, on a `FrontendFeeCharged` after
  the `Swapped` (a split with a fee; regular fee swaps emit the fee first),
  and on more than one `FrontendFeeCharged`. The checks read only the
  receipt, so they also catch splits sent through another contract. A
  one-leg split without a fee decodes correctly. A one-leg split whose fee
  rounds to zero emits no fee event and decodes as a regular swap too; with
  an output token that takes a cut on transfer, its `amountOut` is what
  reached the router, which can exceed what the recipient got.
- Router `Swapped` / `FrontendFeeCharged` logs are now decoded strictly
  (`decodeEventLog`, exact topic count and data length) in `waitForSwap`,
  `waitForSplitSwap` and `quoteSplit`: a malformed router log throws instead
  of being skipped.
- `waitForSwap` / `swapAndWait` return `hash` from the mined receipt
  (`receipt.transactionHash`), which differs from the hash passed in when the
  transaction was replaced in the mempool.

### Added

- `BLOCKZEN` and `BLAZAR` venue constants in `common/pamms`, plus their `blockzen`
  and `blazar` entries in `PAMMS` (and therefore in the `PammName` union). The router
  whitelisted both on 2026-12-15.
- **Split swaps.** `PropAmmRouter.swapSplit` / `swapSplitAndWait` send
  `swapSplitV1` (or `swapSplitWithFeeV1` when `SplitSwapOptions.frontendFee` is
  set), which plans the split on-chain over the whole whitelist: up to
  `MAX_LEGS` (5) propAMM legs plus one coalesced Uniswap V3 leg for the
  remainder. `waitForSplitSwap` decodes every router `Swapped` event into
  `SplitSwapResult.legs` (gross per-leg amounts, execution order) and reports
  the net `amountOut` as emitted (the legs' sum minus the frontend fee; a fee
  split whose output token takes a cut on transfer delivers less). It expects
  exactly one split and throws on a fee before a leg, on more than one fee,
  and on legs that disagree on sender, tokens or recipient. Several router
  swaps by the same sender for the same pair and recipient in one
  transaction cannot be separated and are reported as one.
- `PropAmmRouter.quoteSplit`, which simulates a split swap with
  `eth_simulateV1` under the same state and block overrides `quote` uses and
  returns `SplitQuote` (the swap's return value as the net `amountOut`, legs,
  `gasUsed`, simulated `blockNumber`). With overrides the simulation builds on
  the parent of the snapshot's block, otherwise on `latest`. The simulated
  account must hold `amountIn` of `tokenIn`; RPCs without `eth_simulateV1`
  fail with a specific error. Every simulated call must succeed, and the
  result is checked against the request: account, tokens, input, the fee
  event (recipient, token, payer, amount), the return value against the
  events, and the simulated block number and timestamp. While the router is
  paused, the simulated swap reverts with `EnforcedPause()`.
- `isSplitAvailable()` and `maxSplitVenues()` views, and `gasLimitForSplit`.
- `BPS_DENOMINATOR` (10,000) exported from `propamm/common/helpers`.
- `swapSplitV1: 7,400,000` and `swapSplitWithFeeV1: 7,500,000` in
  `GAS_LIMIT_BY_FUNCTION`. They cover USDC↔WETH splits up to about $1M;
  larger orders need an explicit `gasLimit`, and a split needing more than the
  EIP-7825 cap of 16,777,216 gas cannot execute at all.
- The split functions, `isSplitAvailable`, `MAX_LEGS` and the split errors
  (`ZeroAmount`, `AmountTooLarge`, `TooManyVenues`,
  `QuoteBalanceInvariantViolated`, `SplitAllocationMismatch`) in
  `propAmmRouterAbi`, so split reverts decode by name.
- Types `SplitSwapOptions`, `SplitSwapResult`, `SplitLeg`, `SplitQuote`,
  `SplitQuoteOptions`, and `FeeCharged` (now the type of `SwapResult.fee`).
- `examples/split-quote.ts`.

## [1.13.1] - 2026-12-02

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
  the higher limit times the max fee per gas. Pass `SwapOptions.gasLimit` to
  override per call; `gasLimitFor` reflects the new values.

## [1.13.0] - 2026-12-01

### Added

- `JOLT` venue constant in `common/pamms`, plus its `jolt` entry in `PAMMS`
  (and therefore in the `PammName` union).

## [1.12.0] - 2026-11-17

### Changed

- **`FERMI` (and `PAMMS`'s `fermi` entry) now points at
  `0xF6d5b2FefeC7B420d9990b95790ADFD3D4c4F977`**, Fermi's upgraded contract.
  The previous address was `0x5979458912F80B96d30D4220af8E2e4925A33320`. Code
  that hardcoded the old address must be updated.

## [1.11.0] - 2026-11-05

### Added

- `KALIBER` and `WILBRR` venue constants in `common/pamms`, plus their
  `kaliber` and `wilbrr` entries in `PAMMS` (and therefore in the `PammName`
  union).
- Kaliber's Titan quote address, `0x32b569ac897a034f6ec292531e8ef81a9b4ed9ef`,
  in `QUOTE_ADDRESS_VENUES`.
- Metric's two newer Titan quote addresses,
  `0x810a649974f21bb6d3b2e781597edbdaabe82228` and
  `0x38e6f145586043a030d02f1aa32eb55c65183a1d`, in `QUOTE_ADDRESS_VENUES`.

## [1.10.0] - 2026-10-23

### Changed

- **`TAURUSFI` now points at `0x20861433D9119B866EEB398cb1ad46652A3cF953`**,
  TaurusFi's new contract. The previous address,
  `0x3ce2672Aa806138585920421406Bf0dEcB8130Cb`, no longer receives price
  updates, so quoting it reverts with `StaleUpdate()`. Code that hardcoded the
  old address must be updated.

## [1.9.0] - 2026-10-22

### Added

- `PropAmmRouter.getQuotes`: every whitelisted venue that actually prices
  a pair, best output first. Quotes each venue on its own so a venue that
  cannot serve the pair reverts rather than falling back to Uniswap, and
  drops reverting and zero quotes. The result is the venue list for a
  venue-restricted swap, which skips the on-chain requote of every venue
  that cannot fill.

## [1.8.1] - 2026-10-19

### Changed

- `decimals` values on `PriceLevels`, `PriceLevelsRpcSource` and
  `PriceLevelsWsSource` must be integers from 0 to 255; anything else throws
  when the source is built. A book whose decimals in the table passed to
  `parsePriceLevelsMessage` aren't valid is skipped, instead of throwing.

### Removed

- **The `ethRpcUrl` option** on `PriceLevels`, `PriceLevelsRpcSource` and
  `PriceLevelsWsSource`. A single failed `decimals()` read skipped that token's
  books for the source's lifetime. Pass the decimals of tokens missing from
  `TOKEN_DECIMALS` with `decimals` instead; code that passed `ethRpcUrl` must
  drop it.

### Fixed

- A v2 price rung whose amounts don't fit a uint256 is dropped instead of being
  returned. So is a rung whose input rounds to zero base units, which read as a
  free fill.

## [1.8.0] - 2026-10-16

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
  (`QUOTE_ADDRESS_VENUES` in `common/pamms` maps Kipseli's and Metric's
  publishing addresses), and a book quoting a token without known decimals is
  skipped.
- `PriceLevel.variant` is now optional (`variant?`): the v2 feed doesn't say whether a rung was simulated or
  interpolated, so it is only set for v1 payloads.
- `toStateOverride`'s `pamms` option now also matches an entry whose priced addresses or mapped router
  venue include the listed address, so `METRIC` selects both of Metric's
  entries and `KIPSELI` selects Kipseli's.

### Added

- `TOKEN_DECIMALS` in `common/tokens`: decimals of the tokens Titan's price
  levels quote today, read from each token's `decimals()`.
- `decimals` and `ethRpcUrl` options on `PriceLevels`, `PriceLevelsRpcSource` and `PriceLevelsWsSource`: extra decimals, and an Ethereum RPC URL to read the
  `decimals()` of any other token once and cache it.
- `OverridesSnapshot.pricedAddresses`: the addresses priced from each entry, from the v2 payload.
- `parsePriceLevelsMessage` takes an optional decimals table.
- `QUOTE_ADDRESS_VENUES` in `common/pamms`.

## [1.7.0] - 2026-10-15

### Added

- `GOLIATH` venue constant in `common/pamms`, plus its `goliath` entry in
  `PAMMS` (and therefore in the `PammName` union).

### Changed

- **`METRIC` now points at `0x99Ab7c1C5eab47801F7937075998527a550fbA8a`**,
  Metric's new adapter over its own pool factory, whitelisted on 2026-10-15.
  The previous address is no longer whitelisted on the router, so naming it in
  `venues` selected nothing. Code that hardcoded the old address must be
  updated.

## [1.6.0] - 2026-10-08

### Added

- `STELAXIS` venue constant in `common/pamms`, plus its `stelaxis` entry in
  `PAMMS` (and therefore in the `PammName` union).

### Changed

- **`BEBOP` now points at `0xB09AAA8933626d7E4C48D65dAd2D77021CFBCA9a`** and
  **`TAURUSFI` at `0x3ce2672Aa806138585920421406Bf0dEcB8130Cb`**, the current
  deployments. The previous addresses are no longer whitelisted on the router,
  so naming them in `venues` selected nothing. Code that hardcoded either old
  address must be updated.
- The Bebop default slot that `toStateOverride` zeroes now lands on the new
  `BEBOP` address, which is the key Titan serves Bebop's overrides under.

## [1.5.0] - 2026-09-16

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

## [1.4.0] - 2026-09-07

### Added

- `EL_ZORRO` venue constant in `common/pamms`, plus its `elzorro` entry in
  `PAMMS` (and therefore in the `PammName` union).

### Removed

- `TokenOutBalanceDecreased()` from `propAmmRouterAbi`. The router stopped
  reverting with it when the bespoke Bebop adapter was removed, so viem can no
  longer decode a revert into it.
  ([#67](https://github.com/lambdaclass/propamm-router-contracts/pull/67))

## [1.3.0] - 2026-08-28

### Added

- `TEMPEST`, `TAURUSFI` and `METRIC` venue constants in `common/pamms`, plus
  their `tempest` / `taurusfi` / `metric` entries in `PAMMS` (and therefore in
  the `PammName` union).

### Changed

- **`BEBOP` now points at `0xB09AaA5614916d7AEb59C295C52c92ca82aDdD76`**, the
  current Bebop deployment. Code that hardcoded the previous Bebop address must
  be updated.

## [1.2.2] - 2026-07-01

### Added

- The `swap` and `swapAndWait` functions now attach a hardcoded per-function gas limit and skip
  node gas estimation, which can under-shoot when execution takes a heavier
  branch than it simulated. Override the gas limit per call with the new
  `SwapOptions.gasLimit`.
- `PropAmmRouter.gasLimitFor(opts?)` returns the gas limit a swap will attach
  for the given options (the explicit `gasLimit`, else the per-function
  default) — for previewing the maximum network fee without sending.

## [1.2.1] - 2026-06-25

### Fixed

- State-override quotes now pin the simulated `block.timestamp` to the beacon
  slot's canonical block time (`genesis + slot*12`) instead of the frame's emit
  time, falling back to the emit time when no slot is present. Venues validate
  `block.timestamp` against the state they pushed, which is keyed to the slot.
  ([#61](https://github.com/lambdaclass/propamm-router-contracts/pull/61))

## [1.2.0] - 2026-06-25

### Added

- Browser / injected wallet support: `ContractClient.fromClients` accepts
  prebuilt [viem](https://viem.sh) public and wallet clients (e.g. wagmi's
  `usePublicClient` / `useWalletClient`), so swaps can be signed by a browser
  wallet instead of a raw private key.
  ([#56](https://github.com/lambdaclass/propamm-router-contracts/pull/56))

### Changed

- **Breaking:** the `ContractClient` constructor is now private. Build a client
  from an RPC URL with the new `ContractClient.fromRpc` static method instead of
  `new ContractClient(...)`.
  ([#56](https://github.com/lambdaclass/propamm-router-contracts/pull/56))

## [1.1.0] - 2026-06-24

### Added

- Price levels: subscribe to maker price-level updates and apply them to quotes
  via `PriceLevelsWsSource` (WebSocket) or `PriceLevelsRpcSource` (RPC), plus
  the `PriceLevels` container and related utilities.
  ([#51](https://github.com/lambdaclass/propamm-router-contracts/pull/51))

## [1.0.0] - 2026-06-18

### Added

- Initial release. Core surface for interacting with the `PropAMMRouter`:
  - Router actions: `quote`, `swap`, `waitForSwap`, `approve`, `allowance`, and
    view helpers.
  - State overrides: apply fresh pAMM state to quotes via `OverridesWsSource`
    (WebSocket) or `OverridesRpcSource` (RPC), plus utilities.
  - Shared helpers and types.
