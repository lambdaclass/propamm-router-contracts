use ethrex_common::{Address, H160};
use hex_literal::hex;

// PropAMM venues listed on the router whitelist via `addVenue`.
pub const FERMI: Address = H160(hex!("F6d5b2FefeC7B420d9990b95790ADFD3D4c4F977"));
pub const BEBOP: Address = H160(hex!("B09AAA8933626d7E4C48D65dAd2D77021CFBCA9a"));
pub const KIPSELI: Address = H160(hex!("71e790dd841c8A9061487cb3E78C288E75cE0B3d"));
pub const TEMPEST: Address = H160(hex!("00000003f1ec2379e79F58E12EC6C4F51Ee92149"));
pub const TAURUSFI: Address = H160(hex!("20861433D9119B866EEB398cb1ad46652A3cF953"));
pub const METRIC: Address = H160(hex!("99Ab7c1C5eab47801F7937075998527a550fbA8a"));
pub const EL_ZORRO: Address = H160(hex!("79D282a9e14a9ed1F30F458f9529822448d09B01"));
pub const STELAXIS: Address = H160(hex!("77047Af6CD8f7f84d96A020a2833d24916b75FDE"));
pub const GOLIATH: Address = H160(hex!("4367985A63063fc970b009c6E599e9225181f551"));
pub const KALIBER: Address = H160(hex!("b8D4E06E3038B07B4376ba3020EABCE69F673463"));
pub const WILBRR: Address = H160(hex!("5f4Ae506d1Ae7531544D7F6c6548aD598176C685"));
pub const JOLT: Address = H160(hex!("c72F21E158B62658fdCb745D786A43A205030f3c"));
pub const BLOCKZEN: Address = H160(hex!("C96F780a5d0E16AeD2F83b5A7fd043C5Edf07Ce0"));
pub const BLAZAR: Address = H160(hex!("B405eFF42177073Ec145515E67E1ADCA8144C44C"));

/// Curated propAMM name → venue address mapping, for the `venues` option of
/// quotes and swaps.
///
/// The Uniswap V3 fallback is intentionally absent: its address is router
/// configuration, read it via `PropAmmRouter::fallback_swap_router`.
pub const PAMMS: [(&str, Address); 14] = [
    ("fermi", FERMI),
    ("bebop", BEBOP),
    ("kipseli", KIPSELI),
    ("tempest", TEMPEST),
    ("taurusfi", TAURUSFI),
    ("metric", METRIC),
    ("elzorro", EL_ZORRO),
    ("stelaxis", STELAXIS),
    ("goliath", GOLIATH),
    ("kaliber", KALIBER),
    ("wilbrr", WILBRR),
    ("jolt", JOLT),
    ("blockzen", BLOCKZEN),
    ("blazar", BLAZAR),
];

/// Titan publishes each maker's data under the maker's quote address, which for
/// some makers is not the venue address the router whitelists. This maps those
/// quote addresses to the router venue; makers absent here publish under the
/// venue address itself. Source: the stream-address table in Titan's takers
/// docs.
pub const QUOTE_ADDRESS_VENUES: [(Address, Address); 6] = [
    // Kipseli
    (
        H160(hex!("c9a956b5196dfe110debe8781857bc8b97d32091")),
        KIPSELI,
    ),
    // Kaliber: Titan publishes under a quote address whose entry does not
    // list the router venue among its priced addresses either.
    (
        H160(hex!("32b569ac897a034f6ec292531e8ef81a9b4ed9ef")),
        KALIBER,
    ),
    // Metric publishes under four quote addresses; its venue needs all of
    // them.
    (
        H160(hex!("e844701934d9c6085b292e428f41b911cc0b3872")),
        METRIC,
    ),
    (
        H160(hex!("30a88bf894d1b806125a23ebf23d715496fd7102")),
        METRIC,
    ),
    (
        H160(hex!("810a649974f21bb6d3b2e781597edbdaabe82228")),
        METRIC,
    ),
    (
        H160(hex!("38e6f145586043a030d02f1aa32eb55c65183a1d")),
        METRIC,
    ),
];

/// The router venue Titan's `quote_address` stands for.
pub fn venue_for_quote_address(quote_address: Address) -> Address {
    QUOTE_ADDRESS_VENUES
        .iter()
        .find(|(quote, _)| *quote == quote_address)
        .map_or(quote_address, |(_, venue)| *venue)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::common::helpers::parse_address;
    use crate::common::tokens::{ETH_SENTINEL, USDC, USDT, WETH};
    use std::collections::BTreeMap;
    use std::path::{Path, PathBuf};

    /// Every file-level `address constant` the contracts declare, by name.
    ///
    /// These are compile-time inlined, so they appear in no forge artifact
    /// (no ABI entry, no storage slot, no getter) — the Solidity source is the
    /// only place to read them. Returns `None` when `src/` is absent, e.g. in
    /// an isolated package checkout; set `REQUIRE_CONTRACT_SRC` to make that
    /// case a failure instead, mirroring `REQUIRE_CONTRACT_ABI`.
    fn solidity_address_constants() -> Option<BTreeMap<String, Address>> {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../src");
        let mut files = Vec::new();
        collect_sol_files(&root, &mut files);
        if files.is_empty() {
            if std::env::var("REQUIRE_CONTRACT_SRC").is_ok() {
                panic!(
                    "contract sources required but none found at {}",
                    root.display()
                );
            }
            eprintln!("skipping: no .sol sources under {}", root.display());
            return None;
        }

        let mut found = BTreeMap::new();
        for file in files {
            let source = std::fs::read_to_string(&file).expect("read .sol source");
            for line in source.lines() {
                let Some((name, address)) = parse_address_constant(line) else {
                    continue;
                };
                let previous = found.insert(name.clone(), address);
                assert!(
                    previous.is_none_or(|p| p == address),
                    "conflicting `address constant {name}` declarations in src/"
                );
            }
        }
        Some(found)
    }

    fn collect_sol_files(dir: &Path, out: &mut Vec<PathBuf>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                collect_sol_files(&path, out);
            } else if path.extension().is_some_and(|e| e == "sol") {
                out.push(path);
            }
        }
    }

    /// `address constant NAME = 0x…;` → `(NAME, address)`.
    fn parse_address_constant(line: &str) -> Option<(String, Address)> {
        let rest = line.trim().strip_prefix("address constant ")?;
        let (name, rest) = rest.split_once('=')?;
        let literal = rest.trim().trim_end_matches(';').trim();
        Some((name.trim().to_string(), parse_address(literal).ok()?))
    }

    /// The SDK's addresses must equal the contracts' — they are maintained by
    /// hand in both places. Only tokens are covered: `BEBOP_ROUTER` was dropped
    /// with the bespoke `IBebopRouter` dispatch, so no venue address is
    /// hardcoded in the contracts any more and `PAMMS` has no contract-side
    /// counterpart to check against.
    #[test]
    fn address_constants_match_contract() {
        let Some(solidity) = solidity_address_constants() else {
            return;
        };
        for (name, expected) in [
            ("USDC", USDC),
            ("USDT", USDT),
            ("WETH", WETH),
            ("ETH_SENTINEL", ETH_SENTINEL),
        ] {
            let actual = solidity
                .get(name)
                .unwrap_or_else(|| panic!("`address constant {name}` not found in src/"));
            assert_eq!(
                actual, &expected,
                "{name} drifted: contracts say {actual:#x}, SDK says {expected:#x}"
            );
        }
    }

    /// The venues have no Solidity counterpart to check against: the router
    /// reaches every one of them through the runtime `addVenue` whitelist and
    /// the generic `IPropAMM` interface, so only tokens are hardcoded. If a new
    /// `address constant` appears in `src/`, it is a new hardcoded dispatch
    /// target and the SDKs must mirror it — add it to
    /// `address_constants_match_contract` (and to `PAMMS` if it is a venue).
    #[test]
    fn no_unmirrored_address_constant_in_contracts() {
        let Some(solidity) = solidity_address_constants() else {
            return;
        };
        let mirrored = ["USDC", "USDT", "WETH", "ETH_SENTINEL"];
        let unmirrored: Vec<_> = solidity
            .keys()
            .filter(|name| !mirrored.contains(&name.as_str()))
            .collect();
        assert!(
            unmirrored.is_empty(),
            "unmirrored `address constant`s in src/: {unmirrored:?} — mirror them in the SDK"
        );
    }

    /// `PAMMS` is the curated venue list; it must stay in sync with the
    /// individual constants and carry no duplicates.
    #[test]
    fn pamms_is_consistent() {
        assert_eq!(PAMMS.len(), 14);
        for (name, address) in PAMMS {
            assert_ne!(address, Address::zero(), "{name} is the zero address");
            assert_eq!(
                PAMMS.iter().filter(|(_, a)| *a == address).count(),
                1,
                "{name} is duplicated in PAMMS"
            );
        }
    }
}
