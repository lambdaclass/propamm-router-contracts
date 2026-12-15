/**
 * Split quote: simulate splitting 50,000 USDC -> WETH across the whitelisted
 * venues and print the legs the router would execute.
 *
 * There is no on-chain split quote, so `quoteSplit` simulates the swap with
 * `eth_simulateV1` (under the same Titan pAMM state overrides `quote` uses).
 * The RPC must implement `eth_simulateV1`, and the simulated account must hold
 * the input: nothing is signed or sent, so any funded address works.
 *
 * Build the SDK first, then run (Node >= 22.18 runs TypeScript directly):
 *
 *   pnpm build
 *   node examples/split-quote.ts
 *
 * Override with RPC_URL / ACCOUNT / ROUTER_ADDRESS / AMOUNT_USDC.
 */
import { ContractClient } from "propamm/client";
import { PropAmmRouter } from "propamm/router";
import { USDC, WETH } from "propamm/common/tokens";
import { PAMMS } from "propamm/common/pamms";
import { formatUnits, parseUnits } from "propamm/common/helpers";
import { mainnet } from "propamm/common/chains";
import type { Address } from "propamm";

const RPC_URL = process.env.RPC_URL ?? "https://ethereum-rpc.publicnode.com";
// A large mainnet USDC holder, used only as the simulated sender.
const ACCOUNT = (process.env.ACCOUNT ?? "0x37305B1cD40574E4C5Ce33f8e8306Be057fD7341") as Address;
// mainnet router deployment
const ROUTER_ADDRESS = (process.env.ROUTER_ADDRESS ??
  "0x4DdF368080CD7946db5b459aD591c350158175e1") as Address;
const AMOUNT_USDC = process.env.AMOUNT_USDC ?? "50000";

const client = ContractClient.fromRpc({ rpcUrl: RPC_URL, chain: mainnet });
const router = new PropAmmRouter(client, ROUTER_ADDRESS);

const venueNames: Record<string, string> = {};
for (const [name, address] of Object.entries(PAMMS)) {
  venueNames[address.toLowerCase()] = name;
}
venueNames[(await router.fallbackSwapRouter()).toLowerCase()] = "uniswap";
const venueName = (address: Address) => venueNames[address.toLowerCase()] ?? address;

if (!(await router.isSplitAvailable())) {
  throw new Error("split swaps are unavailable: the whitelist exceeds maxSplitVenues");
}

const amountIn = parseUnits(AMOUNT_USDC, 6);
const quote = await router.quoteSplit(USDC, WETH, amountIn, { account: ACCOUNT });
router.overrides.close?.(); // stop the overrides stream so the process exits now

console.log(
  `split quote at block ${quote.blockNumber ?? "latest (no overrides)"}: ` +
    `${formatUnits(amountIn, 6)} USDC -> ${formatUnits(quote.amountOut, 18)} WETH`,
);
for (const leg of quote.legs) {
  console.log(
    `  ${venueName(leg.venue)}: ${formatUnits(leg.amountIn, 6)} USDC -> ${formatUnits(leg.amountOut, 18)} WETH`,
  );
}
console.log(`gas used: ${quote.gasUsed}`);
