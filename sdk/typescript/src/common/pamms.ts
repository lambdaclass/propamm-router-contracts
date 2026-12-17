import type { Address } from "viem";

// PropAMM venues listed on the router whitelist via `addVenue`.
export const FERMI: Address = "0xF6d5b2FefeC7B420d9990b95790ADFD3D4c4F977";
export const BEBOP: Address = "0xB09AAA8933626d7E4C48D65dAd2D77021CFBCA9a";
export const KIPSELI: Address = "0x71e790dd841c8A9061487cb3E78C288E75cE0B3d";
export const TEMPEST: Address = "0x00000003f1ec2379e79F58E12EC6C4F51Ee92149";
export const TAURUSFI: Address = "0x20861433D9119B866EEB398cb1ad46652A3cF953";
export const METRIC: Address = "0x99Ab7c1C5eab47801F7937075998527a550fbA8a";
export const EL_ZORRO: Address = "0x79D282a9e14a9ed1F30F458f9529822448d09B01";
export const STELAXIS: Address = "0x77047Af6CD8f7f84d96A020a2833d24916b75FDE";
export const GOLIATH: Address = "0x4367985A63063fc970b009c6E599e9225181f551";
export const KALIBER: Address = "0xb8D4E06E3038B07B4376ba3020EABCE69F673463";
export const WILBRR: Address = "0x5f4Ae506d1Ae7531544D7F6c6548aD598176C685";
export const JOLT: Address = "0xc72F21E158B62658fdCb745D786A43A205030f3c";
export const BLOCKZEN: Address = "0xC96F780a5d0E16AeD2F83b5A7fd043C5Edf07Ce0";
export const BLAZAR: Address = "0xB405eFF42177073Ec145515E67E1ADCA8144C44C";

/**
 * Curated propAMM name → venue address mapping, for the `venues` option of
 * quotes and swaps.
 *
 * The Uniswap V3 fallback is intentionally absent: its address is router
 * configuration, read it via `PropAmmRouter.fallbackSwapRouter()`.
 */
export const PAMMS = {
  fermi: FERMI,
  bebop: BEBOP,
  kipseli: KIPSELI,
  tempest: TEMPEST,
  taurusfi: TAURUSFI,
  metric: METRIC,
  elzorro: EL_ZORRO,
  stelaxis: STELAXIS,
  goliath: GOLIATH,
  kaliber: KALIBER,
  wilbrr: WILBRR,
  jolt: JOLT,
  blockzen: BLOCKZEN,
  blazar: BLAZAR,
} as const satisfies Record<string, Address>;

export type PammName = keyof typeof PAMMS;

/**
 * Titan publishes each maker's data under the maker's quote address, which for
 * some makers is not the venue address the router whitelists. This maps those
 * quote addresses (lowercased) to the router venue; makers absent here publish
 * under the venue address itself. Source: the stream-address table in Titan's
 * takers docs.
 */
export const QUOTE_ADDRESS_VENUES: Readonly<Record<string, Address>> = {
  // Kipseli
  "0xc9a956b5196dfe110debe8781857bc8b97d32091": KIPSELI,
  // Kaliber: Titan publishes under a quote address whose entry does not list
  // the router venue among its priced addresses either.
  "0x32b569ac897a034f6ec292531e8ef81a9b4ed9ef": KALIBER,
  // Metric publishes under four quote addresses; its venue needs all of them.
  "0xe844701934d9c6085b292e428f41b911cc0b3872": METRIC,
  "0x30a88bf894d1b806125a23ebf23d715496fd7102": METRIC,
  "0x810a649974f21bb6d3b2e781597edbdaabe82228": METRIC,
  "0x38e6f145586043a030d02f1aa32eb55c65183a1d": METRIC,
};
