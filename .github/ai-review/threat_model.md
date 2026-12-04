# propamm-router-contracts

`PropAMMRouter` is a single-hop swap router on Ethereum mainnet that holds no funds between swaps. It
quotes a swap at every whitelisted PropAMM (an on-chain market maker that fills at prices its maker
publishes every block) and at Uniswap V3, executes at the best venue, splits across up to `MAX_LEGS`
venues plus a coalesced Uniswap remainder, and falls back to Uniswap V3 when the chosen venue reverts
or under-delivers. It sits behind a UUPS proxy and is upgraded in place. This repo also ships three
SDKs that mirror one surface (`sdk/typescript`, `sdk/rust`, `sdk/python`), published to npm,
crates.io and PyPI.

Attacker-controlled: every swap and quote argument (tokens, amounts, recipient, deadline, venue
lists), `msg.value`, the tokens themselves (fee-on-transfer, no return value, reentrant callbacks),
and the venues' behaviour, since a whitelisted PropAMM can revert, under-deliver or report a
capacity it does not honour. In the SDKs, Titan's state-override and price-book streams and the RPC
responses.

What the system must guarantee:
- Every admin entrypoint is `restricted` through `RouterAccessManager`, with its role and delay:
  `UPGRADER_ROLE` (upgrades, fallback and fee config, rescue; long delay), `GUARDIAN_ROLE` (`pause`,
  instant), `RESUMER_ROLE` (`unpause`, delayed), `LISTING_ROLE` (`addVenue` / `removeVenue`, shorter
  delay). No initializer or `reinitializer` is reachable by a stranger.
- Storage is only appended to: no variable inserted, reordered or removed.
- On every path the recipient receives at least `amountOutMin`, measured on what it actually got,
  after any fee, before the deadline. A `*WithFeeV1` fee never exceeds `bps` of the output.
- Only whitelisted venues are reachable from a swap or quote, and the Uniswap fallback fee tier never
  resolves to `0`.
- On ETH paths `msg.value` equals `amountIn`. No tokens, ETH or allowance stay in the router after a
  swap. Swap entrypoints stay `nonReentrant`, and `pause` stops every swap.
- The split planner never places a leg beyond the capacity its venue reported, discards a venue whose
  `fillableAmountIn` exceeds `amountIn` instead of clamping it, and loses no input between the legs
  and the Uniswap remainder.
- `quoteV1` and `quoteVenueV1` are not `view` on purpose: some venues price by executing and
  reverting. The Uniswap remainder of a split is bounded only by the aggregate `amountOutMin`.
- SDKs: private keys and RPC URLs carrying tokens never reach logs or errors; every quote `eth_call`
  carries Titan's overrides and the block-number override; transactions use the right
  `amountOutMin`, deadline, `value` and recipient; selectors, ABIs and venue addresses match the
  contract and each other in all three languages.
