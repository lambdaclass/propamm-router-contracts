# swap

Swap through the best-quoting venue (across all whitelisted venues by default, or restricted to a subset of selected venues); falls back to Uniswap V3 if the chosen venue fails to fill. Returns the transaction hash — pair with [`waitForSwap`](/typescript/router/waitForSwap), or use `swapAndWait` to do both in one call.

```ts
swap(params: SwapParams, opts?: SwapOptions): Promise<Hash>
swapAndWait(params: SwapParams, opts?: SwapOptions): Promise<SwapResult>
```

## Usage

::: code-group

```ts [example.ts]
import { applySlippage, deadlineIn, parseEther } from "propamm/common/helpers";
import { ETH_SENTINEL, USDC } from "propamm/common/tokens";
import { account, router } from "./config";

const amountIn = parseEther("1");
const { amountOut } = await router.quote(ETH_SENTINEL, USDC, amountIn);

const hash = await router.swap({
  tokenIn: ETH_SENTINEL,
  tokenOut: USDC,
  amountIn,
  amountOutMin: applySlippage(amountOut, 50),
  recipient: account.address,
  deadline: deadlineIn(300),
});
```

```ts [config.ts]
import { ContractClient } from "propamm/client";
import { PropAmmRouter } from "propamm/router";
import { mainnet } from "propamm/common/chains";
import { privateKeyToAccount } from "propamm/common/accounts";

export const account = privateKeyToAccount("0x...");
export const client = ContractClient.fromRpc({
  rpcUrl: "https://...",
  chain: mainnet,
  account,
});
export const router = new PropAmmRouter(client); // defaults to the mainnet router proxy
```

:::

## Returns

`Hash`

The transaction hash. The transaction is simulated before sending, so
reverts surface as errors without spending gas.

## swapAndWait

Same parameters; additionally waits for the receipt and decodes the outcome.
Returns [`SwapResult`](/typescript/router/waitForSwap#returns).

```ts
const result = await router.swapAndWait({ ...params });
```

## Parameters

### params

- **Type:** [`SwapParams`](/typescript/types#swapparams)

The parameters shared by every swap entrypoint — see the type for
field-by-field docs. Derive `amountOutMin` from a quote with
`applySlippage`, and `deadline` with `deadlineIn`.

```ts
const hash = await router.swap({
  // ...
  amountOutMin: applySlippage(amountOut, 50), // quote - 0.5%
});
```

### opts (optional)

- **Type:** [`SwapOptions`](/typescript/types#swapoptions)

Per-swap options: restrict the venues and/or charge a frontend fee.

`venues` restricts the swap: a single entry executes through that venue
directly (reverting `UnknownVenue` on a non-venue address), several
re-quote on-chain and fill via the best of them. Must be non-empty when
present; omit to swap through the best-quoting venue overall.

```ts
import { PAMMS } from "propamm/common/pamms";

// exactly this venue
const hash = await router.swap(params, { venues: [PAMMS.kipseli] });

// best of a subset
const hash2 = await router.swap(params, { venues: [PAMMS.fermi, PAMMS.bebop] });
```

`frontendFee` skims a fee from the output token, paid to its `recipient`.
`bps` must be an integer in `[1, MAX_FEE_BPS]` (100 = 1%) — validated
before sending. With a fee, `amountOutMin` is the **net** minimum the
recipient must receive after the fee, and the decoded result's `fee` field
(via [`waitForSwap`](/typescript/router/waitForSwap)) carries the charged
amount and recipient.

```ts
const hash = await router.swap(params, {
  frontendFee: { bps: 25, recipient: "0x..." }, // 0.25% to the fee recipient
});
```

`gasLimit` sets an explicit transaction gas limit, overriding the per-function
default described below.

```ts
const hash = await router.swap(params, { gasLimit: 5_000_000n });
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
| split (`swapSplit`) | 7,400,000 | 7,500,000 |

The bound covers every whitelisted venue's costliest quote, the costliest
execution path (a venue under-fills and the Uniswap fallback runs), and the fee
skim. A transaction is only charged for the gas it uses, but the sender's
balance must cover the limit times the max fee per gas.

The split row is not such a bound: split planning gas grows with the order
size and with the whitelist, so no fixed limit covers every order. It was
sampled on USDC↔WETH against the live 14-venue whitelist and covers splits up
to about $1M (the most a $1M split needed was about 6.3M gas). A $2.5M split
took 7.7M–23.2M (median 10.4M); for larger orders set
`SplitSwapOptions.gasLimit`. EIP-7825 caps a transaction at 16,777,216 gas, so
a split that needs more cannot execute at all: size the order down or use
`swap`. In those runs, a split given less gas than it needed reverted rather
than filling differently.

Pass [`SwapOptions.gasLimit`](/typescript/types#swapoptions) to override the
default for a call.

## gasLimitFor

Returns the gas limit [`swap`](#swap) / `swapAndWait` will attach for a given
`SwapOptions` — the explicit `gasLimit` if set, otherwise the hardcoded
per-function default. Pure (no RPC), so it's suited to previewing the maximum
network fee (`gasLimit × gas price`) or sizing a balance check before sending.

```ts
gasLimitFor(opts?: SwapOptions): bigint
```

```ts
import { PAMMS } from "propamm/common/pamms";

router.gasLimitFor(); // all-venues swap
router.gasLimitFor({ venues: [PAMMS.kipseli] }); // single-venue (cheapest)
router.gasLimitFor({ venues: [PAMMS.fermi, PAMMS.bebop] }); // selected-venues
router.gasLimitFor({ gasLimit: 5_000_000n }); // explicit override → 5000000n

// fee preview
const gasPrice = await client.publicClient.getGasPrice();
const maxFeeWei = router.gasLimitFor({ venues }) * gasPrice;
```

## Split swaps

`swapSplit` splits one exact-input swap across the whitelisted venues instead
of routing it through the single best one. The router plans the split
**on-chain** in the same transaction: it probes every whitelisted venue,
places up to `MAX_LEGS` (5) propAMM legs, and sends any remainder, plus the
input of any leg that fails at execution, to Uniswap V3 as one coalesced
leg. It takes the same [`SwapParams`](/typescript/types#swapparams) as `swap`
and returns the transaction hash; `swapSplitAndWait` also waits and decodes
the legs.

```ts
swapSplit(params: SwapParams, opts?: SplitSwapOptions): Promise<Hash>
swapSplitAndWait(params: SwapParams, opts?: SplitSwapOptions): Promise<SplitSwapResult>
waitForSplitSwap(hash: Hash): Promise<SplitSwapResult>
gasLimitForSplit(opts?: SplitSwapOptions): bigint
```

```ts
import { applySlippage, deadlineIn, parseUnits } from "propamm/common/helpers";
import { USDC, WETH } from "propamm/common/tokens";
import { account, client, router } from "./config";

const amountIn = parseUnits("50000", 6);
const quote = await router.quoteSplit(USDC, WETH, amountIn); // simulates from the signer

const approval = await client.waitForTransaction(await router.approve(USDC, amountIn));
if (approval.status !== "success") throw new Error("approval reverted");
const result = await router.swapSplitAndWait({
  tokenIn: USDC,
  tokenOut: WETH,
  amountIn,
  amountOutMin: applySlippage(quote.amountOut, 30), // set it tight, see below
  recipient: account.address,
  deadline: deadlineIn(300),
});
for (const leg of result.legs) console.log(leg.venue, leg.amountIn, leg.amountOut);
```

[`SplitSwapOptions`](/typescript/types#splitswapoptions) has only
`frontendFee` and `gasLimit`; there is no `venues` option, since a split
always plans over the whole whitelist. With `frontendFee` set the call goes
through `swapSplitWithFeeV1`, and `amountOutMin` is the **net** minimum after
the fee.

### Legs and fees

The router emits one `Swapped` event per executed leg, in execution order,
with the Uniswap remainder last (its `venue` is
[`fallbackSwapRouter()`](/typescript/router/views#fallbackswaprouter)).
[`waitForSplitSwap`](/typescript/router/waitForSwap#waitforsplitswap) decodes
them into [`SplitSwapResult`](/typescript/types#splitswapresult):

- `legs[i].amountOut` is the leg's **gross** output, as emitted.
- `amountOut` is the **net** amount as emitted: the sum of the legs' outputs
  minus `fee.amount` (`fee` comes from `FrontendFeeCharged`). With a fee and
  an output token that takes a cut on transfer, the recipient receives less;
  the router measures that amount but emits no event carrying it.
- `amountIn` is the sum of the legs' inputs, which equals the swapped input.

A split emits its `FrontendFeeCharged` after every leg, while regular fee
swaps emit it before their `Swapped`; the SDK uses that order to tell them
apart (see [`waitForSwap`](/typescript/router/waitForSwap)).

### Set `amountOutMin` tight

The plan is recomputed at execution, so the executed legs can differ from a
[`quoteSplit`](/typescript/router/quote#quotesplit) simulation. A leg that
fails at execution has its input absorbed into the Uniswap remainder, which is
floored only by the aggregate shortfall against `amountOutMin`. That
shortfall is zero whenever the legs that filled already clear
`amountOutMin`, so the merged slice is exposed to MEV in the common case.
`amountOutMin` is the only protection: derive it from a fresh quote with a
small slippage.

### Availability

Split swaps revert `TooManyVenues` once the whitelist grows past the router's
[`maxSplitVenues()`](/typescript/router/views#maxsplitvenues). Check
[`isSplitAvailable()`](/typescript/router/views#issplitavailable) first:

```ts
if (!(await router.isSplitAvailable())) {
  // fall back to router.swap(...)
}
```

### Gas

Split swaps attach the `swapSplitV1` / `swapSplitWithFeeV1` gas limits from
the [table above](#gas-limits). `gasLimitForSplit` returns the limit
`swapSplit` will attach: the explicit `gasLimit` if set, otherwise the
per-function default.

```ts
router.gasLimitForSplit(); // 7400000n
router.gasLimitForSplit({ frontendFee: { bps: 25, recipient: "0x..." } }); // 7500000n
router.gasLimitForSplit({ gasLimit: 12_000_000n }); // 12000000n
```
