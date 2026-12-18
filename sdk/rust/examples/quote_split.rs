//! Quote a split swap: simulate selling 50,000 USDC for WETH across every
//! whitelisted venue, with Titan's pAMM state overrides applied.
//!
//! Run:
//!
//!   cargo run --example quote_split
//!
//! `quote_split` simulates the approvals and the swap through
//! `eth_simulateV1`, so the RPC must support that method and ACCOUNT must
//! hold the USDC. Defaults target mainnet through a public RPC with a large
//! USDC holder as the simulated sender. Override with RPC_URL /
//! ROUTER_ADDRESS / ACCOUNT / AMOUNT_USDC.

use propamm::common::helpers::{format_ether, format_units, parse_address, parse_units};
use propamm::common::tokens::{USDC, WETH};
use propamm::router::SplitQuoteOptions;
use propamm::{ContractClient, PropAmmRouter};

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let rpc_url =
        std::env::var("RPC_URL").unwrap_or_else(|_| "https://ethereum-rpc.publicnode.com".into());
    // mainnet router deployment
    let router_address = parse_address(
        &std::env::var("ROUTER_ADDRESS")
            .unwrap_or_else(|_| "0x4DdF368080CD7946db5b459aD591c350158175e1".into()),
    )?;
    // holds billions of USDC on mainnet
    let account = parse_address(
        &std::env::var("ACCOUNT")
            .unwrap_or_else(|_| "0x37305B1cD40574E4C5Ce33f8e8306Be057fD7341".into()),
    )?;
    let amount_in = parse_units(
        &std::env::var("AMOUNT_USDC").unwrap_or_else(|_| "50000".into()),
        6,
    )?;

    let router = PropAmmRouter::new(ContractClient::connect(&rpc_url)?, router_address);
    let quote = router
        .quote_split_with(
            USDC,
            WETH,
            amount_in,
            &SplitQuoteOptions {
                account: Some(account),
                ..Default::default()
            },
        )
        .await?;

    match quote.block_number {
        Some(block) => println!("simulated block {block} (pAMM overrides applied)"),
        None => println!("simulated on latest (no pAMM overrides)"),
    }
    println!(
        "quote: {} USDC -> {} WETH, {} gas; legs:",
        format_units(amount_in, 6),
        format_ether(quote.amount_out),
        quote.gas_used
    );
    for leg in &quote.legs {
        println!(
            "  {:#x}: {} USDC -> {} WETH",
            leg.venue,
            format_units(leg.amount_in, 6),
            format_ether(leg.amount_out)
        );
    }

    Ok(())
}
