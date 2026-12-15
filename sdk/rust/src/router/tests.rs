use std::collections::HashMap;

use ethrex_common::types::{Transaction, TxKind};
use serde_json::{Value, json};

use super::split::{split_swap_call, split_totals};
use super::*;
use crate::common::helpers::parse_address;
use crate::common::tokens::{USDC, WETH};
use crate::overrides::{ContractDiffs, SlotDiffs};
use crate::test_support::{FakeNode, Reply};

/// Two real `eth_simulateV1` call results from mainnet state (USDC -> WETH
/// split swaps, one plain and one with a 10 bps fee), plus a real reverted
/// call (`amountIn = 0` -> `ZeroAmount()`).
const FIXTURES: &str = include_str!("../../tests/fixtures/split_simulate.json");

fn fixtures() -> Value {
    serde_json::from_str(FIXTURES).expect("fixture JSON")
}

fn address(value: &Value) -> Address {
    parse_address(value.as_str().expect("address string")).expect("address")
}

fn router_address() -> Address {
    address(&fixtures()["router"])
}

fn tx_hash() -> H256 {
    H256::repeat_byte(0x77)
}

/// An `eth_getTransactionReceipt` result carrying `logs` (fixture logs, which
/// only have address/topics/data).
fn receipt_json(status: bool, logs: &Value) -> Value {
    let block_hash = format!("{:#x}", H256::repeat_byte(0xbb));
    let logs: Vec<Value> = logs
        .as_array()
        .expect("logs array")
        .iter()
        .enumerate()
        .map(|(index, log)| {
            json!({
                "address": log["address"],
                "topics": log["topics"],
                "data": log["data"],
                "logIndex": format!("{index:#x}"),
                "removed": false,
                "transactionHash": format!("{:#x}", tx_hash()),
                "transactionIndex": "0x0",
                "blockHash": block_hash,
                "blockNumber": "0x1",
            })
        })
        .collect();
    json!({
        "type": "0x2",
        "status": if status { "0x1" } else { "0x0" },
        "cumulativeGasUsed": "0x5208",
        "logsBloom": format!("0x{}", "00".repeat(256)),
        "logs": logs,
        "transactionHash": format!("{:#x}", tx_hash()),
        "transactionIndex": "0x0",
        "from": "0x000000000000000000000000000000000000f00d",
        "to": format!("{:#x}", router_address()),
        "contractAddress": null,
        "gasUsed": "0x5208",
        "effectiveGasPrice": "0x1",
        "blockHash": block_hash,
        "blockNumber": "0x1",
    })
}

/// An `eth_getTransactionByHash` result for a call to `to` with `input`.
fn transaction_json(to: Address, input: &[u8]) -> Value {
    json!({
        "hash": format!("{:#x}", tx_hash()),
        "from": SENDER,
        "to": format!("{to:#x}"),
        "input": format!("0x{}", hex::encode(input)),
        "type": "0x2",
    })
}

/// A plain `swapV1` call to the router.
fn plain_swap_transaction() -> Value {
    let calldata = encode(abi::SWAP, &fixture_params("plain").values()).unwrap();
    transaction_json(router_address(), &calldata)
}

fn receipt_node(status: bool, logs: Value) -> FakeNode {
    receipt_node_with_transaction(status, logs, plain_swap_transaction())
}

fn receipt_node_with_transaction(status: bool, logs: Value, transaction: Value) -> FakeNode {
    FakeNode::start(move |method, _| -> Reply {
        match method {
            "eth_getTransactionReceipt" => Ok(receipt_json(status, &logs)),
            "eth_getTransactionByHash" => Ok(transaction.clone()),
            other => Err(json!({ "code": -32601, "message": format!("unexpected {other}") })),
        }
    })
}

fn router_on(node: &FakeNode) -> PropAmmRouter {
    let client = ContractClient::connect(&node.url).expect("client");
    PropAmmRouter::new(client, router_address())
}

#[tokio::test]
async fn wait_for_swap_rejects_a_receipt_with_several_swapped_logs() {
    let node = receipt_node(true, fixtures()["plain"]["call"]["logs"].clone());
    let error = router_on(&node)
        .wait_for_swap(tx_hash())
        .await
        .expect_err("a two-leg receipt is not a single swap");
    let message = error.to_string();
    assert!(
        message.contains("wait_for_split_swap") && message.contains("2 Swapped"),
        "got: {message}"
    );
}

// The fixture's raw router `Swapped` logs, read off by hand: the first leg
// fills on a propAMM venue, the second is the Uniswap remainder (the
// fallback router, SwapRouter02).
const PAMM_LEG_VENUE: &str = "0xb8d4e06e3038b07b4376ba3020eabce69f673463";
const UNISWAP_LEG_VENUE: &str = "0x68b3465833fb72a70ecdf485e0e4c7bd8665fc45";
const PAMM_LEG_IN: u64 = 0x1_7487_6e80;
const PAMM_LEG_OUT: u64 = 0x3dda_dde3_677b_ac00;
const UNISWAP_LEG_IN: u64 = 0xa_2fb4_0580;
const UNISWAP_LEG_OUT: u128 = 0x1_b025_a200_1748_240e;
const FEE_AMOUNT: u64 = 0x7e_76e9_7188_e65a;
const DEAD: &str = "0x000000000000000000000000000000000000dEaD";
const SENDER: &str = "0x000000000000000000000000000000000000f00d";

fn expected_legs() -> Vec<SplitLeg> {
    vec![
        SplitLeg {
            venue: parse_address(PAMM_LEG_VENUE).unwrap(),
            amount_in: U256::from(PAMM_LEG_IN),
            amount_out: U256::from(PAMM_LEG_OUT),
        },
        SplitLeg {
            venue: parse_address(UNISWAP_LEG_VENUE).unwrap(),
            amount_in: U256::from(UNISWAP_LEG_IN),
            amount_out: U256::from(UNISWAP_LEG_OUT),
        },
    ]
}

fn sender() -> Address {
    parse_address(SENDER).unwrap()
}

fn fixture_amount_in(case: &str) -> U256 {
    U256::from(fixtures()[case]["amount_in"].as_u64().expect("amount_in"))
}

fn fixture_return_value(case: &str) -> U256 {
    let text = fixtures()[case]["call"]["returnData"]
        .as_str()
        .expect("returnData")
        .trim_start_matches("0x")
        .to_string();
    U256::from_str_radix(&text, 16).expect("returnData word")
}

fn fixture_logs(case: &str) -> Vec<RpcLogInfo> {
    serde_json::from_value(fixtures()[case]["call"]["logs"].clone()).expect("fixture logs")
}

#[test]
fn fixture_logs_decode_into_every_router_leg_in_log_order() {
    for case in ["plain", "with_fee"] {
        let decoded = decode_swap_logs(router_address(), &fixture_logs(case)).unwrap();
        let legs: Vec<SplitLeg> = decoded
            .swaps
            .iter()
            .map(|swap| SplitLeg {
                venue: swap.market_maker,
                amount_in: swap.amount_in,
                amount_out: swap.amount_out,
            })
            .collect();
        assert_eq!(legs, expected_legs(), "{case}");
        assert!(decoded.swaps.iter().all(|swap| swap.recipient == sender()));

        let totals = split_totals(&decoded.swaps, decoded.fee.as_ref()).unwrap();
        assert_eq!(totals.amount_in, fixture_amount_in(case), "{case}");
        // The contract's invariant: return value == SUM(gross legs) - fee.
        assert_eq!(totals.amount_out, fixture_return_value(case), "{case}");
        assert_eq!(totals.recipient, sender());
    }
}

#[test]
fn fee_fixture_decodes_its_frontend_fee_charged_event() {
    let plain = decode_swap_logs(router_address(), &fixture_logs("plain")).unwrap();
    assert!(plain.fee.is_none());

    let with_fee = decode_swap_logs(router_address(), &fixture_logs("with_fee")).unwrap();
    let fee = with_fee.fee.expect("FrontendFeeCharged");
    assert_eq!(fee.recipient, parse_address(DEAD).unwrap());
    assert_eq!(fee.amount, U256::from(FEE_AMOUNT));
}

#[test]
fn decoding_ignores_swapped_logs_from_other_addresses() {
    // The same logs attributed to a different router yield nothing.
    let decoded = decode_swap_logs(Address::repeat_byte(0x99), &fixture_logs("plain")).unwrap();
    assert!(decoded.swaps.is_empty());
}

#[test]
fn split_totals_fail_when_legs_disagree_on_the_recipient() {
    let mut swaps = decode_swap_logs(router_address(), &fixture_logs("plain"))
        .unwrap()
        .swaps;
    swaps[1].recipient = Address::repeat_byte(0x01);
    assert!(matches!(split_totals(&swaps, None), Err(Error::Abi(_))));
}

#[test]
fn split_totals_fail_when_the_fee_exceeds_the_gross_output() {
    let swaps = decode_swap_logs(router_address(), &fixture_logs("plain"))
        .unwrap()
        .swaps;
    let fee = FeeCharged {
        recipient: parse_address(DEAD).unwrap(),
        amount: U256::from(UNISWAP_LEG_OUT) * 2,
    };
    assert!(matches!(
        split_totals(&swaps, Some(&fee)),
        Err(Error::Abi(_))
    ));
}

#[tokio::test]
async fn wait_for_split_swap_decodes_every_leg_and_the_fee() {
    let node = receipt_node(true, fixtures()["with_fee"]["call"]["logs"].clone());
    let result = router_on(&node)
        .wait_for_split_swap(tx_hash())
        .await
        .unwrap();

    assert_eq!(result.hash, tx_hash());
    assert_eq!(result.legs, expected_legs());
    assert_eq!(result.amount_in, fixture_amount_in("with_fee"));
    assert_eq!(result.amount_out, fixture_return_value("with_fee"));
    assert_eq!(result.recipient, sender());
    let fee = result.fee.expect("fee");
    assert_eq!(fee.recipient, parse_address(DEAD).unwrap());
    assert_eq!(fee.amount, U256::from(FEE_AMOUNT));
}

#[tokio::test]
async fn wait_for_split_swap_without_a_fee_reports_the_gross_total() {
    let node = receipt_node(true, fixtures()["plain"]["call"]["logs"].clone());
    let result = router_on(&node)
        .wait_for_split_swap(tx_hash())
        .await
        .unwrap();
    assert!(result.fee.is_none());
    assert_eq!(result.legs.len(), 2);
    assert_eq!(result.amount_out, fixture_return_value("plain"));
}

#[tokio::test]
async fn wait_for_split_swap_fails_on_a_reverted_receipt() {
    let node = receipt_node(false, json!([]));
    let error = router_on(&node)
        .wait_for_split_swap(tx_hash())
        .await
        .unwrap_err();
    assert!(
        matches!(error, Error::TransactionReverted { hash, .. } if hash == tx_hash()),
        "got: {error:?}"
    );
}

#[tokio::test]
async fn wait_for_split_swap_fails_without_router_swapped_logs() {
    let router = format!("{:#x}", router_address());
    let foreign: Vec<Value> = fixtures()["plain"]["call"]["logs"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|log| log["address"] != router.as_str())
        .cloned()
        .collect();
    assert_eq!(foreign.len(), 13);
    let node = receipt_node(true, Value::Array(foreign));
    let error = router_on(&node)
        .wait_for_split_swap(tx_hash())
        .await
        .unwrap_err();
    assert!(
        matches!(
            error,
            Error::MissingEvent {
                event: "Swapped",
                ..
            }
        ),
        "got: {error:?}"
    );
}

#[tokio::test]
async fn wait_for_swap_still_decodes_a_single_swapped_log() {
    // Keep the first router Swapped log, drop the second.
    let router = format!("{:#x}", router_address());
    let mut seen = 0;
    let logs: Vec<Value> = fixtures()["plain"]["call"]["logs"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|log| {
            if log["address"] != router.as_str() {
                return true;
            }
            seen += 1;
            seen == 1
        })
        .cloned()
        .collect();
    let node = receipt_node(true, Value::Array(logs));
    let result = router_on(&node).wait_for_swap(tx_hash()).await.unwrap();
    assert_eq!(result.executed_venue, expected_legs()[0].venue);
    assert_eq!(result.amount_in, U256::from(PAMM_LEG_IN));
    assert_eq!(result.amount_out, U256::from(PAMM_LEG_OUT));
}

fn word(calldata: &[u8], index: usize) -> U256 {
    U256::from_big_endian(&calldata[4 + 32 * index..4 + 32 * (index + 1)])
}

fn fixture_calldata(case: &str) -> Vec<u8> {
    let text = fixtures()[case]["calldata"].as_str().unwrap().to_string();
    hex::decode(text.trim_start_matches("0x")).unwrap()
}

/// The params the fixture calls were made with; the deadline is read back
/// from their calldata.
fn fixture_params(case: &str) -> SwapParams {
    SwapParams {
        token_in: address(&fixtures()[case]["token_in"]),
        token_out: address(&fixtures()[case]["token_out"]),
        amount_in: fixture_amount_in(case),
        amount_out_min: U256::zero(),
        recipient: sender(),
        deadline: word(&fixture_calldata(case), 5),
    }
}

fn fixture_fee() -> FrontendFee {
    FrontendFee {
        bps: 10,
        recipient: parse_address(DEAD).unwrap(),
    }
}

#[test]
fn split_swap_calldata_matches_the_calls_the_fixtures_simulated() {
    let plain = split_swap_call(&fixture_params("plain"), None).unwrap();
    assert_eq!(plain.signature, abi::SWAP_SPLIT);
    assert_eq!(plain.calldata, fixture_calldata("plain"));
    assert_eq!(plain.value, None);

    let with_fee = split_swap_call(&fixture_params("with_fee"), Some(&fixture_fee())).unwrap();
    assert_eq!(with_fee.signature, abi::SWAP_SPLIT_WITH_FEE);
    assert_eq!(with_fee.calldata, fixture_calldata("with_fee"));
}

#[test]
fn split_swap_attaches_value_only_for_eth_input() {
    let mut params = fixture_params("plain");
    params.token_in = ETH_SENTINEL;
    let call = split_swap_call(&params, None).unwrap();
    assert_eq!(call.value, Some(params.amount_in));
}

#[test]
fn split_options_reject_an_invalid_fee() {
    let params = fixture_params("plain");
    for fee in [
        FrontendFee {
            bps: 0,
            recipient: parse_address(DEAD).unwrap(),
        },
        FrontendFee {
            bps: MAX_FEE_BPS + 1,
            recipient: parse_address(DEAD).unwrap(),
        },
        FrontendFee {
            bps: 10,
            recipient: Address::zero(),
        },
    ] {
        let error = split_swap_call(&params, Some(&fee)).unwrap_err();
        assert!(
            matches!(error, Error::InvalidInput(_)),
            "{fee:?}: {error:?}"
        );
    }
}

/// anvil's default account #0.
const TEST_KEY: &str = "0xac0974bec39a17e36ba4a6b4d238ff944bacb478cbed5efcae784d7bf4f2ff80";

/// A node that accepts transactions: just enough of the RPC surface for
/// `ContractClient::send`, recording the raw transactions it receives.
fn sending_node() -> FakeNode {
    FakeNode::start(|method, _| -> Reply {
        match method {
            "eth_chainId" => Ok(json!("0x1")),
            "eth_getTransactionCount" => Ok(json!("0x0")),
            "eth_gasPrice" => Ok(json!("0x3b9aca00")),
            "eth_maxPriorityFeePerGas" => Ok(json!("0x1")),
            "eth_sendRawTransaction" => Ok(json!(format!("{:#x}", tx_hash()))),
            other => Err(json!({ "code": -32601, "message": format!("unexpected {other}") })),
        }
    })
}

fn sent_transactions(node: &FakeNode) -> Vec<Transaction> {
    node.params_of("eth_sendRawTransaction")
        .iter()
        .map(|params| {
            let raw = params[0].as_str().unwrap().trim_start_matches("0x");
            Transaction::decode_canonical(&hex::decode(raw).unwrap()).unwrap()
        })
        .collect()
}

#[tokio::test]
async fn swap_split_sends_the_split_selector_with_its_gas_limit() {
    let node = sending_node();
    let client = ContractClient::connect_with_signer(&node.url, TEST_KEY).unwrap();
    let router = PropAmmRouter::new(client, router_address());
    let params = fixture_params("plain");

    let hash = router.swap_split(&params).await.unwrap();
    assert_eq!(hash, tx_hash());
    router
        .swap_split_with(
            &params,
            &SplitSwapOptions {
                frontend_fee: Some(fixture_fee()),
                gas_limit: None,
            },
        )
        .await
        .unwrap();
    router
        .swap_split_with(
            &params,
            &SplitSwapOptions {
                frontend_fee: None,
                gas_limit: Some(7_777_777),
            },
        )
        .await
        .unwrap();

    let sent = sent_transactions(&node);
    assert_eq!(sent.len(), 3);
    let selector =
        |signature: &str| keccak_hash::keccak(signature.as_bytes()).as_bytes()[..4].to_vec();

    assert_eq!(sent[0].to(), TxKind::Call(router_address()));
    assert_eq!(sent[0].data().to_vec(), fixture_calldata("plain"));
    assert_eq!(sent[0].gas_limit(), 7_400_000);
    assert_eq!(sent[0].value(), U256::zero());

    assert_eq!(sent[1].data()[..4], selector(abi::SWAP_SPLIT_WITH_FEE)[..]);
    assert_eq!(sent[1].gas_limit(), 7_500_000);

    assert_eq!(sent[2].data()[..4], selector(abi::SWAP_SPLIT)[..]);
    assert_eq!(sent[2].gas_limit(), 7_777_777);
}

#[tokio::test]
async fn swap_split_pays_eth_input_as_value() {
    let node = sending_node();
    let client = ContractClient::connect_with_signer(&node.url, TEST_KEY).unwrap();
    let router = PropAmmRouter::new(client, router_address());
    let mut params = fixture_params("plain");
    params.token_in = ETH_SENTINEL;
    params.token_out = USDC;

    router.swap_split(&params).await.unwrap();
    let sent = sent_transactions(&node);
    assert_eq!(sent[0].value(), params.amount_in);
}

#[tokio::test]
async fn swap_split_rejects_an_invalid_fee_before_sending() {
    let node = sending_node();
    let client = ContractClient::connect_with_signer(&node.url, TEST_KEY).unwrap();
    let router = PropAmmRouter::new(client, router_address());
    let opts = SplitSwapOptions {
        frontend_fee: Some(FrontendFee {
            bps: MAX_FEE_BPS + 1,
            recipient: parse_address(DEAD).unwrap(),
        }),
        gas_limit: None,
    };
    let error = router
        .swap_split_with(&fixture_params("plain"), &opts)
        .await
        .unwrap_err();
    assert!(matches!(error, Error::InvalidInput(_)), "got: {error:?}");
    assert!(node.params_of("eth_sendRawTransaction").is_empty());
}

/// A successful `approve` result: `true`, distinguishable from a swap's.
fn approve_result() -> Value {
    json!({
        "status": "0x1",
        "returnData": format!("{:#066x}", 1),
        "gasUsed": "0xb4e2",
        "logs": [],
    })
}

/// A node answering `eth_simulateV1` with `calls` as block 0's results.
fn simulating_node(calls: Vec<Value>) -> FakeNode {
    FakeNode::start(move |method, _| -> Reply {
        match method {
            "eth_simulateV1" => Ok(json!([{ "number": "0x1", "calls": calls }])),
            other => Err(json!({ "code": -32601, "message": format!("unexpected {other}") })),
        }
    })
}

fn erc20_quote_node(swap_result: Value) -> FakeNode {
    simulating_node(vec![approve_result(), approve_result(), swap_result])
}

/// A pAMM snapshot pinned to the fixture's Titan block.
fn titan_snapshot() -> OverridesSnapshot {
    let mut slots = SlotDiffs::new();
    slots.insert(H256::repeat_byte(0x01), U256::from(42u64));
    let mut contracts = ContractDiffs::new();
    contracts.insert(Address::repeat_byte(0x11), slots);
    let mut per_pamm = HashMap::new();
    per_pamm.insert(Address::repeat_byte(0x22), contracts);
    OverridesSnapshot {
        block_number: Some(26_637_540),
        slot: Some(14_000_000),
        timestamp_ns: None,
        per_pamm,
        priced_addresses: HashMap::new(),
    }
}

fn approve_calldata(amount: U256) -> String {
    let data = encode(
        abi::ERC20_APPROVE,
        &[
            abi::Value::Address(router_address()),
            abi::Value::Uint(amount),
        ],
    )
    .unwrap();
    format!("0x{}", hex::encode(data))
}

fn hex_data(data: &[u8]) -> String {
    format!("0x{}", hex::encode(data))
}

/// The one `eth_simulateV1` request's payload and base block tag.
fn simulate_request(node: &FakeNode) -> (Value, Value) {
    let requests = node.params_of("eth_simulateV1");
    assert_eq!(requests.len(), 1, "one eth_simulateV1 request");
    let params = requests[0].as_array().expect("params array");
    assert_eq!(params.len(), 2);
    (params[0].clone(), params[1].clone())
}

fn simulate_payload(node: &FakeNode) -> Value {
    let (payload, base_block) = simulate_request(node);
    assert_eq!(base_block, "latest");
    payload
}

#[tokio::test]
async fn quote_split_simulates_approvals_then_the_swap_with_snapshot_overrides() {
    let node = erc20_quote_node(fixtures()["plain"]["call"].clone());
    let router = router_on(&node);
    let snapshot = titan_snapshot();
    let block_time = snapshot.block_time_secs().unwrap();
    let expected_state = to_state_override(&snapshot, &ToStateOverrideOptions::default());
    let amount_in = fixture_amount_in("plain");

    let quote = router
        .quote_split_with(
            USDC,
            WETH,
            amount_in,
            &SplitQuoteOptions {
                overrides: QuoteOverrides::Snapshot(snapshot),
                account: Some(sender()),
                ..Default::default()
            },
        )
        .await
        .unwrap();

    assert_eq!(quote.amount_out, fixture_return_value("plain"));
    assert_eq!(quote.legs, expected_legs());
    assert_eq!(quote.gas_used, 0x29_7fe5);
    assert_eq!(quote.block_number, Some(26_637_540));

    let (payload, base_block) = simulate_request(&node);
    assert_eq!(base_block, format!("{:#x}", 26_637_539u64));
    assert_eq!(payload["validation"], false);
    let blocks = payload["blockStateCalls"].as_array().unwrap();
    assert_eq!(blocks.len(), 1);
    let block = &blocks[0];
    assert_eq!(
        block["blockOverrides"],
        json!({ "number": "0x19674e4", "time": format!("{block_time:#x}") })
    );
    assert_eq!(block["stateOverrides"], expected_state.to_rpc_value());

    let expected_swap = split_swap_call(
        &SwapParams {
            token_in: USDC,
            token_out: WETH,
            amount_in,
            amount_out_min: U256::zero(),
            recipient: sender(),
            deadline: U256::from(block_time + 3600),
        },
        None,
    )
    .unwrap();
    let usdc = format!("{USDC:#x}");
    let router_hex = format!("{:#x}", router_address());
    assert_eq!(
        block["calls"],
        json!([
            { "from": SENDER, "to": usdc, "data": approve_calldata(U256::zero()) },
            { "from": SENDER, "to": usdc, "data": approve_calldata(amount_in) },
            { "from": SENDER, "to": router_hex, "data": hex_data(&expected_swap.calldata) },
        ])
    );
}

#[tokio::test]
async fn quote_split_with_a_fee_simulates_the_fee_entrypoint_and_returns_the_net_output() {
    let node = erc20_quote_node(fixtures()["with_fee"]["call"].clone());
    let quote = router_on(&node)
        .quote_split_with(
            USDC,
            WETH,
            fixture_amount_in("with_fee"),
            &SplitQuoteOptions {
                overrides: QuoteOverrides::Skip,
                account: Some(sender()),
                frontend_fee: Some(fixture_fee()),
                ..Default::default()
            },
        )
        .await
        .unwrap();

    assert_eq!(quote.amount_out, fixture_return_value("with_fee"));
    assert_eq!(quote.legs, expected_legs());
    assert_eq!(quote.gas_used, 0x29_ce8f);

    let payload = simulate_payload(&node);
    let swap = &payload["blockStateCalls"][0]["calls"][2];
    let data = swap["data"].as_str().unwrap().to_string();
    let selector =
        hex::encode(&keccak_hash::keccak(abi::SWAP_SPLIT_WITH_FEE.as_bytes()).as_bytes()[..4]);
    assert!(data.starts_with(&format!("0x{selector}")), "{data}");
}

#[tokio::test]
async fn quote_split_for_eth_input_sends_only_the_swap_with_value_and_no_overrides() {
    let node = simulating_node(vec![fixtures()["plain"]["call"].clone()]);
    let amount_in = U256::from(10u64).pow(U256::from(18u64));
    let before = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();

    let quote = router_on(&node)
        .quote_split_with(
            ETH_SENTINEL,
            USDC,
            amount_in,
            &SplitQuoteOptions {
                overrides: QuoteOverrides::Skip,
                account: Some(sender()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let after = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    assert_eq!(quote.block_number, None);

    let payload = simulate_payload(&node);
    let block = &payload["blockStateCalls"][0];
    assert!(block.get("blockOverrides").is_none(), "{block}");
    assert!(block.get("stateOverrides").is_none(), "{block}");
    let calls = block["calls"].as_array().unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0]["to"], format!("{:#x}", router_address()));
    assert_eq!(calls[0]["value"], format!("{amount_in:#x}"));

    let data = hex::decode(calls[0]["data"].as_str().unwrap().trim_start_matches("0x")).unwrap();
    assert_eq!(
        word(&data, 0),
        U256::from_big_endian(ETH_SENTINEL.as_bytes())
    );
    assert_eq!(word(&data, 2), amount_in);
    assert_eq!(word(&data, 3), U256::zero(), "amountOutMin");
    assert_eq!(
        word(&data, 4),
        U256::from_big_endian(sender().as_bytes()),
        "recipient"
    );
    let deadline = word(&data, 5);
    assert!(
        U256::from(before + 3600) <= deadline && deadline <= U256::from(after + 3600),
        "deadline {deadline} not now + 3600"
    );
}

#[tokio::test]
async fn quote_split_surfaces_a_failed_swap_as_the_named_revert() {
    let node = erc20_quote_node(fixtures()["zero_amount_revert"]["call"].clone());
    let error = router_on(&node)
        .quote_split_with(
            USDC,
            WETH,
            U256::zero(),
            &SplitQuoteOptions {
                overrides: QuoteOverrides::Skip,
                account: Some(sender()),
                ..Default::default()
            },
        )
        .await
        .unwrap_err();
    match error {
        Error::Revert { message, data } => {
            assert!(message.contains("ZeroAmount()"), "got: {message}");
            assert_eq!(data, Some(vec![0x1f, 0x2a, 0x20, 0x05]));
        }
        other => panic!("expected a revert, got {other:?}"),
    }
}

#[tokio::test]
async fn quote_split_reports_a_node_without_eth_simulate_v1() {
    let node = FakeNode::start(|_, _| -> Reply {
        Err(json!({ "code": -32601, "message": "Method not found" }))
    });
    let error = router_on(&node)
        .quote_split_with(
            USDC,
            WETH,
            U256::one(),
            &SplitQuoteOptions {
                overrides: QuoteOverrides::Skip,
                account: Some(sender()),
                ..Default::default()
            },
        )
        .await
        .unwrap_err();
    let message = error.to_string();
    assert!(
        message.contains("this RPC does not support eth_simulateV1, which quote_split needs"),
        "got: {message}"
    );
}

#[tokio::test]
async fn quote_split_fails_when_the_node_returns_fewer_call_results() {
    let node = simulating_node(vec![fixtures()["plain"]["call"].clone()]);
    let error = router_on(&node)
        .quote_split_with(
            USDC,
            WETH,
            U256::one(),
            &SplitQuoteOptions {
                overrides: QuoteOverrides::Skip,
                account: Some(sender()),
                ..Default::default()
            },
        )
        .await
        .unwrap_err();
    assert!(matches!(error, Error::Abi(_)), "got: {error:?}");
}

#[tokio::test]
async fn quote_split_fails_on_a_call_result_without_gas_used() {
    let mut swap = fixtures()["plain"]["call"].clone();
    swap.as_object_mut().unwrap().remove("gasUsed");
    let node = erc20_quote_node(swap);
    let error = router_on(&node)
        .quote_split_with(
            USDC,
            WETH,
            U256::one(),
            &SplitQuoteOptions {
                overrides: QuoteOverrides::Skip,
                account: Some(sender()),
                ..Default::default()
            },
        )
        .await
        .unwrap_err();
    assert!(matches!(error, Error::Abi(_)), "got: {error:?}");
}

#[tokio::test]
async fn quote_split_needs_an_account_or_a_signer() {
    let node = erc20_quote_node(fixtures()["plain"]["call"].clone());
    let error = router_on(&node)
        .quote_split_with(
            USDC,
            WETH,
            U256::one(),
            &SplitQuoteOptions {
                overrides: QuoteOverrides::Skip,
                ..Default::default()
            },
        )
        .await
        .unwrap_err();
    assert!(matches!(error, Error::InvalidInput(_)), "got: {error:?}");
    assert!(node.params_of("eth_simulateV1").is_empty());
}

#[tokio::test]
async fn quote_split_defaults_the_account_to_the_signer() {
    let node = erc20_quote_node(fixtures()["plain"]["call"].clone());
    let client = ContractClient::connect_with_signer(&node.url, TEST_KEY).unwrap();
    let signer = client.signer_address().unwrap();
    let router = PropAmmRouter::new(client, router_address());
    router
        .quote_split_with(
            USDC,
            WETH,
            U256::one(),
            &SplitQuoteOptions {
                overrides: QuoteOverrides::Skip,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let payload = simulate_payload(&node);
    for call in payload["blockStateCalls"][0]["calls"].as_array().unwrap() {
        assert_eq!(call["from"], format!("{signer:#x}"));
    }
}

#[tokio::test]
async fn quote_split_rejects_an_invalid_fee_before_simulating() {
    let node = erc20_quote_node(fixtures()["plain"]["call"].clone());
    let error = router_on(&node)
        .quote_split_with(
            USDC,
            WETH,
            U256::one(),
            &SplitQuoteOptions {
                overrides: QuoteOverrides::Skip,
                account: Some(sender()),
                frontend_fee: Some(FrontendFee {
                    bps: 0,
                    recipient: parse_address(DEAD).unwrap(),
                }),
                ..Default::default()
            },
        )
        .await
        .unwrap_err();
    assert!(matches!(error, Error::InvalidInput(_)), "got: {error:?}");
    assert!(node.params_of("eth_simulateV1").is_empty());
}

#[test]
fn decoding_fails_on_a_swapped_log_without_its_indexed_topics() {
    let mut logs = fixture_logs("plain");
    let router_log = logs
        .iter_mut()
        .find(|log| log.address == router_address())
        .unwrap();
    router_log.topics.truncate(2);
    assert!(matches!(
        decode_swap_logs(router_address(), &logs),
        Err(Error::Abi(_))
    ));
}

#[test]
fn split_totals_fail_when_legs_disagree_on_sender_or_tokens() {
    for field in ["sender", "tokenIn", "tokenOut"] {
        let mut swaps = decode_swap_logs(router_address(), &fixture_logs("plain"))
            .unwrap()
            .swaps;
        let other = Address::repeat_byte(0x01);
        match field {
            "sender" => swaps[1].sender = other,
            "tokenIn" => swaps[1].token_in = other,
            _ => swaps[1].token_out = other,
        }
        match split_totals(&swaps, None) {
            Err(Error::Abi(message)) => assert!(message.contains(field), "{message}"),
            other => panic!("{field}: expected an Abi error, got {other:?}"),
        }
    }
}

#[test]
fn decoding_fails_on_a_second_frontend_fee_charged_event() {
    let mut logs = fixture_logs("with_fee");
    let fee_topic = abi::event_topic(abi::FRONTEND_FEE_CHARGED_EVENT);
    let fee_log = logs
        .iter()
        .find(|log| log.address == router_address() && log.topics[0] == fee_topic)
        .unwrap()
        .clone();
    logs.push(fee_log);
    assert!(matches!(
        decode_swap_logs(router_address(), &logs),
        Err(Error::Abi(_))
    ));
}

#[tokio::test]
async fn quote_split_fails_when_the_return_value_disagrees_with_the_legs() {
    let mut swap = fixtures()["with_fee"]["call"].clone();
    // The gross total: what a decoder that forgot the fee would report.
    swap["returnData"] = json!(format!("{:#066x}", fixture_return_value("plain")));
    let node = erc20_quote_node(swap);
    let error = router_on(&node)
        .quote_split_with(
            USDC,
            WETH,
            fixture_amount_in("with_fee"),
            &SplitQuoteOptions {
                overrides: QuoteOverrides::Skip,
                account: Some(sender()),
                frontend_fee: Some(fixture_fee()),
                ..Default::default()
            },
        )
        .await
        .unwrap_err();
    assert!(matches!(error, Error::Abi(_)), "got: {error:?}");
}

/// The fee fixture with its second router `Swapped` log dropped: what a
/// one-leg split with a fee emits (one GROSS `Swapped`, one fee event).
fn one_leg_split_logs() -> Value {
    let router = format!("{:#x}", router_address());
    let swapped = format!("{:#x}", abi::event_topic(abi::SWAPPED_EVENT));
    let mut seen = 0;
    let logs: Vec<Value> = fixtures()["with_fee"]["call"]["logs"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|log| {
            if log["address"] != router.as_str() || log["topics"][0] != swapped.as_str() {
                return true;
            }
            seen += 1;
            seen == 1
        })
        .cloned()
        .collect();
    Value::Array(logs)
}

#[tokio::test]
async fn wait_for_swap_rejects_a_direct_one_leg_split_call() {
    for (case, fee) in [("plain", None), ("with_fee", Some(fixture_fee()))] {
        let call = split_swap_call(&fixture_params(case), fee.as_ref()).unwrap();
        let node = receipt_node_with_transaction(
            true,
            one_leg_split_logs(),
            transaction_json(router_address(), &call.calldata),
        );
        let error = router_on(&node)
            .wait_for_swap(tx_hash())
            .await
            .expect_err("a split call is not a single swap");
        let message = error.to_string();
        assert!(
            message.contains("wait_for_split_swap") && message.contains("split entrypoint"),
            "{case}: {message}"
        );
    }
}

#[tokio::test]
async fn wait_for_swap_cannot_see_a_split_reached_through_another_contract() {
    let call = split_swap_call(&fixture_params("with_fee"), Some(&fixture_fee())).unwrap();
    let node = receipt_node_with_transaction(
        true,
        one_leg_split_logs(),
        transaction_json(Address::repeat_byte(0x55), &call.calldata),
    );
    let result = router_on(&node).wait_for_swap(tx_hash()).await.unwrap();
    assert_eq!(result.amount_out, U256::from(PAMM_LEG_OUT));
}

#[tokio::test]
async fn wait_for_swap_fails_when_the_node_does_not_know_the_transaction() {
    let node = receipt_node_with_transaction(true, one_leg_split_logs(), Value::Null);
    let error = router_on(&node).wait_for_swap(tx_hash()).await.unwrap_err();
    assert!(error.to_string().contains("not found"), "got: {error}");
}

#[tokio::test]
async fn swap_and_wait_does_not_fetch_the_transaction() {
    let logs = one_leg_split_logs();
    let node = FakeNode::start(move |method, _| -> Reply {
        match method {
            "eth_chainId" => Ok(json!("0x1")),
            "eth_getTransactionCount" => Ok(json!("0x0")),
            "eth_gasPrice" => Ok(json!("0x3b9aca00")),
            "eth_maxPriorityFeePerGas" => Ok(json!("0x1")),
            "eth_sendRawTransaction" => Ok(json!(format!("{:#x}", tx_hash()))),
            "eth_getTransactionReceipt" => Ok(receipt_json(true, &logs)),
            other => Err(json!({ "code": -32601, "message": format!("unexpected {other}") })),
        }
    });
    let client = ContractClient::connect_with_signer(&node.url, TEST_KEY).unwrap();
    let router = PropAmmRouter::new(client, router_address());

    let result = router
        .swap_and_wait(&fixture_params("plain"))
        .await
        .unwrap();

    assert_eq!(result.amount_out, U256::from(PAMM_LEG_OUT));
    assert!(node.params_of("eth_getTransactionByHash").is_empty());
}
