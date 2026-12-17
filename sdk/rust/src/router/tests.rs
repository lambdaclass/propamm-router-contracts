use std::collections::HashMap;

use ethrex_common::types::{Transaction, TxKind};
use serde_json::{Value, json};

use super::split::{ExpectedSplit, split_quote_from_simulation, split_swap_call, split_totals};
use super::*;
use crate::client::{SimulatedBlock, SimulatedCallResult};
use crate::common::helpers::parse_address;
use crate::common::tokens::{USDC, WETH};
use crate::overrides::{BEACON_GENESIS_TS, ContractDiffs, SECS_PER_SLOT, SlotDiffs};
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

        let totals = split_totals(&decoded).unwrap();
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
    assert_eq!(fee.token, WETH);
    assert_eq!(fee.amount, U256::from(FEE_AMOUNT));
    assert_eq!(fee.payer, sender());
}

#[test]
fn decoding_ignores_swapped_logs_from_other_addresses() {
    // The same logs attributed to a different router yield nothing.
    let decoded = decode_swap_logs(Address::repeat_byte(0x99), &fixture_logs("plain")).unwrap();
    assert!(decoded.swaps.is_empty());
}

#[test]
fn split_totals_fail_when_legs_disagree_on_the_recipient() {
    let mut logs = decode_swap_logs(router_address(), &fixture_logs("plain")).unwrap();
    logs.swaps[1].recipient = Address::repeat_byte(0x01);
    assert!(matches!(split_totals(&logs), Err(Error::Abi(_))));
}

#[test]
fn split_totals_fail_when_the_fee_exceeds_the_gross_output() {
    let mut logs = decode_swap_logs(router_address(), &fixture_logs("plain")).unwrap();
    logs.fee = Some(FeeEvent {
        recipient: parse_address(DEAD).unwrap(),
        token: WETH,
        amount: U256::from(UNISWAP_LEG_OUT) * 2,
        payer: sender(),
    });
    logs.swaps_before_fee = logs.swaps.len();
    assert!(matches!(split_totals(&logs), Err(Error::Abi(_))));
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
async fn swap_split_signs_the_requested_min_output_and_recipient() {
    let selector =
        |signature: &str| keccak_hash::keccak(signature.as_bytes()).as_bytes()[..4].to_vec();
    for (signature, fee) in [
        (abi::SWAP_SPLIT, None),
        (abi::SWAP_SPLIT_WITH_FEE, Some(fixture_fee())),
    ] {
        let node = sending_node();
        let client = ContractClient::connect_with_signer(&node.url, TEST_KEY).unwrap();
        let router = PropAmmRouter::new(client, router_address());
        let min_out = U256::from(35_000_000_000_000_000_000u128) + 12_345;
        let recipient = Address::repeat_byte(0x7e);
        let params = SwapParams {
            amount_out_min: min_out,
            recipient,
            ..fixture_params("with_fee")
        };

        router
            .swap_split_with(
                &params,
                &SplitSwapOptions {
                    frontend_fee: fee,
                    gas_limit: None,
                },
            )
            .await
            .unwrap();

        let sent = sent_transactions(&node);
        let data = sent[0].data();
        assert_eq!(data[..4], selector(signature)[..], "{signature}");
        assert_eq!(word(data, 2), params.amount_in, "{signature} amountIn");
        assert_eq!(word(data, 3), min_out, "{signature} amountOutMin");
        assert_eq!(
            word(data, 4),
            U256::from_big_endian(recipient.as_bytes()),
            "{signature} recipient"
        );
        assert_eq!(word(data, 5), params.deadline, "{signature} deadline");
    }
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
    let node = simulating_node_at(
        Some(26_637_540),
        Some(titan_block_time()),
        vec![
            approve_result(),
            approve_result(),
            fixtures()["plain"]["call"].clone(),
        ],
    );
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
    let node = simulating_node(vec![fixtures()["eth_in"]["call"].clone()]);
    let account = address(&fixtures()["eth_in"]["sender"]);
    let amount_in = fixture_amount_in("eth_in");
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
                account: Some(account),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let after = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    assert_eq!(quote.amount_out, U256::from(0x53d8_cac4u64));
    assert_eq!(
        quote.legs,
        vec![SplitLeg {
            venue: parse_address(UNISWAP_LEG_VENUE).unwrap(),
            amount_in,
            amount_out: U256::from(0x53d8_cac4u64),
        }]
    );
    assert_eq!(quote.block_number, None);

    let payload = simulate_payload(&node);
    let block = &payload["blockStateCalls"][0];
    assert!(block.get("blockOverrides").is_none(), "{block}");
    assert!(block.get("stateOverrides").is_none(), "{block}");
    let calls = block["calls"].as_array().unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0]["to"], format!("{:#x}", router_address()));
    assert_eq!(calls[0]["from"], format!("{account:#x}"));
    assert_eq!(calls[0]["value"], format!("{amount_in:#x}"));

    let data = hex::decode(calls[0]["data"].as_str().unwrap().trim_start_matches("0x")).unwrap();
    let fixture = fixture_calldata("eth_in");
    assert_eq!(data[..4 + 5 * 32], fixture[..4 + 5 * 32]);
    assert_eq!(word(&data, 3), U256::zero(), "amountOutMin");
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
    let client = ContractClient::connect_with_signer("http://127.0.0.1:1", TEST_KEY).unwrap();
    let signer = client.signer_address().unwrap();
    let node = erc20_quote_node(with_address_replaced(
        fixtures()["plain"]["call"].clone(),
        sender(),
        signer,
    ));
    let client = ContractClient::connect_with_signer(&node.url, TEST_KEY).unwrap();
    let router = PropAmmRouter::new(client, router_address());
    router
        .quote_split_with(
            USDC,
            WETH,
            fixture_amount_in("plain"),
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
        let mut logs = decode_swap_logs(router_address(), &fixture_logs("plain")).unwrap();
        let other = Address::repeat_byte(0x01);
        match field {
            "sender" => logs.swaps[1].sender = other,
            "tokenIn" => logs.swaps[1].token_in = other,
            _ => logs.swaps[1].token_out = other,
        }
        match split_totals(&logs) {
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
async fn quote_split_fails_when_the_return_value_exceeds_the_legs_net() {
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

/// Router logs of the fee fixture reordered to `order`: `S1`/`S2` are its two
/// `Swapped` logs, `F` its `FrontendFeeCharged`. Other contracts' logs are
/// kept, in front.
fn router_logs_in_order(order: &[&str]) -> Value {
    let router = format!("{:#x}", router_address());
    let swapped = format!("{:#x}", abi::event_topic(abi::SWAPPED_EVENT));
    let logs = fixtures()["with_fee"]["call"]["logs"]
        .as_array()
        .unwrap()
        .clone();
    let (router_logs, mut out): (Vec<Value>, Vec<Value>) = logs
        .into_iter()
        .partition(|log| log["address"] == router.as_str());
    let swaps: Vec<&Value> = router_logs
        .iter()
        .filter(|log| log["topics"][0] == swapped.as_str())
        .collect();
    let fee = router_logs
        .iter()
        .find(|log| log["topics"][0] != swapped.as_str())
        .unwrap();
    assert_eq!(swaps.len(), 2);
    for name in order {
        out.push(match *name {
            "S1" => swaps[0].clone(),
            "S2" => swaps[1].clone(),
            "F" => fee.clone(),
            other => panic!("unknown log {other}"),
        });
    }
    Value::Array(out)
}

/// What a one-leg split with a fee emits: one GROSS `Swapped`, then the fee.
fn one_leg_split_logs() -> Value {
    router_logs_in_order(&["S1", "F"])
}

#[tokio::test]
async fn wait_for_swap_rejects_a_one_leg_fee_split_without_fetching_the_transaction() {
    let call = split_swap_call(&fixture_params("with_fee"), Some(&fixture_fee())).unwrap();
    let node = receipt_node_with_transaction(
        true,
        one_leg_split_logs(),
        transaction_json(Address::repeat_byte(0x55), &call.calldata),
    );
    let error = router_on(&node)
        .wait_for_swap(tx_hash())
        .await
        .expect_err("a fee charged after Swapped is a split");
    let message = error.to_string();
    assert!(message.contains("wait_for_split_swap"), "got: {message}");
    assert!(node.params_of("eth_getTransactionByHash").is_empty());
}

#[tokio::test]
async fn wait_for_swap_decodes_a_regular_fee_swap() {
    let node = receipt_node(true, router_logs_in_order(&["F", "S1"]));
    let result = router_on(&node).wait_for_swap(tx_hash()).await.unwrap();
    assert_eq!(result.amount_out, U256::from(PAMM_LEG_OUT));
    assert_eq!(result.executed_venue, expected_legs()[0].venue);
    let fee = result.fee.expect("fee");
    assert_eq!(fee.recipient, parse_address(DEAD).unwrap());
    assert_eq!(fee.amount, U256::from(FEE_AMOUNT));
    assert!(node.params_of("eth_getTransactionByHash").is_empty());
}

#[tokio::test]
async fn wait_for_swap_decodes_a_one_leg_split_without_a_fee_as_a_regular_swap() {
    let node = receipt_node(true, router_logs_in_order(&["S1"]));
    let result = router_on(&node).wait_for_swap(tx_hash()).await.unwrap();
    assert_eq!(result.amount_in, U256::from(PAMM_LEG_IN));
    assert_eq!(result.amount_out, U256::from(PAMM_LEG_OUT));
    assert!(result.fee.is_none());
    assert!(node.params_of("eth_getTransactionByHash").is_empty());
}

#[tokio::test]
async fn swap_and_wait_does_not_fetch_the_transaction() {
    let logs = router_logs_in_order(&["F", "S1"]);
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
    assert!(result.fee.is_some());
    assert!(node.params_of("eth_getTransactionByHash").is_empty());
}

#[tokio::test]
async fn wait_for_split_swap_rejects_a_fee_charged_before_a_swapped() {
    for order in [&["F", "S1"][..], &["S1", "F", "S2"][..]] {
        let node = receipt_node(true, router_logs_in_order(order));
        let error = router_on(&node)
            .wait_for_split_swap(tx_hash())
            .await
            .expect_err("a fee before a Swapped is not one split");
        assert!(matches!(error, Error::Abi(_)), "{order:?}: {error:?}");
    }
}

#[tokio::test]
async fn wait_for_split_swap_rejects_two_fee_splits_in_one_receipt() {
    let mut logs = fixtures()["with_fee"]["call"]["logs"]
        .as_array()
        .unwrap()
        .clone();
    logs.extend(logs.clone());
    let node = receipt_node(true, Value::Array(logs));
    let error = router_on(&node)
        .wait_for_split_swap(tx_hash())
        .await
        .unwrap_err();
    assert!(matches!(error, Error::Abi(_)), "got: {error:?}");
}

#[test]
fn decoding_fails_on_malformed_router_logs() {
    for case in [
        "Swapped data cut short",
        "Swapped data with a trailing word",
        "fee data empty",
        "fee data with a trailing word",
        "fee with only its recipient topic",
        "Swapped with an extra topic",
        "fee with an extra topic",
    ] {
        let event = if case.starts_with("Swapped") {
            abi::SWAPPED_EVENT
        } else {
            abi::FRONTEND_FEE_CHARGED_EVENT
        };
        let mut logs = fixture_logs("with_fee");
        let log = logs
            .iter_mut()
            .find(|log| log.address == router_address() && log.topics[0] == abi::event_topic(event))
            .unwrap();
        match case {
            "Swapped data cut short" => log.data = log.data.slice(..96),
            "fee data empty" => log.data = Default::default(),
            "fee with only its recipient topic" => log.topics.truncate(2),
            "Swapped with an extra topic" | "fee with an extra topic" => {
                log.topics.push(H256::repeat_byte(0x01))
            }
            _ => log.data = [log.data.to_vec(), vec![0u8; 32]].concat().into(),
        }
        assert!(
            matches!(
                decode_swap_logs(router_address(), &logs),
                Err(Error::Abi(_))
            ),
            "{case}"
        );
    }
}

fn quote_opts(account: Address) -> SplitQuoteOptions {
    SplitQuoteOptions {
        overrides: QuoteOverrides::Skip,
        account: Some(account),
        ..Default::default()
    }
}

#[tokio::test]
async fn quote_split_rejects_a_simulation_of_a_different_trade() {
    let plain = fixtures()["plain"]["call"].clone();
    let amount_in = fixture_amount_in("plain");
    let cases = [
        ("tokenIn", WETH, WETH, amount_in, sender()),
        ("tokenOut", USDC, USDC, amount_in, sender()),
        ("amountIn", USDC, WETH, amount_in + 1, sender()),
        (
            "sender/recipient",
            USDC,
            WETH,
            amount_in,
            Address::repeat_byte(0x42),
        ),
    ];
    for (case, token_in, token_out, amount_in, account) in cases {
        let node = erc20_quote_node(plain.clone());
        let error = router_on(&node)
            .quote_split_with(token_in, token_out, amount_in, &quote_opts(account))
            .await
            .expect_err(case);
        assert!(matches!(error, Error::Abi(_)), "{case}: {error:?}");
    }
}

/// The plain fixture's swap result with every router `Swapped` log's sender
/// (topic 1) or recipient (data word 2) set to `who`.
fn plain_swap_with_swapped_field(field: &str, who: Address) -> Value {
    let router = format!("{:#x}", router_address());
    let swapped = format!("{:#x}", abi::event_topic(abi::SWAPPED_EVENT));
    let word = format!("{:0>64}", hex::encode(who.as_bytes()));
    let mut swap = fixtures()["plain"]["call"].clone();
    for log in swap["logs"].as_array_mut().unwrap() {
        if log["address"] != router.as_str() || log["topics"][0] != swapped.as_str() {
            continue;
        }
        match field {
            "sender" => log["topics"][1] = json!(format!("0x{word}")),
            "recipient" => {
                let data = log["data"].as_str().unwrap().trim_start_matches("0x");
                log["data"] = json!(format!("0x{}{word}{}", &data[..128], &data[192..]));
            }
            other => panic!("unknown field {other}"),
        }
    }
    swap
}

#[tokio::test]
async fn quote_split_rejects_legs_from_or_to_another_account() {
    for field in ["sender", "recipient"] {
        let swap = plain_swap_with_swapped_field(field, Address::repeat_byte(0x42));
        let node = erc20_quote_node(swap);
        let error = router_on(&node)
            .quote_split_with(
                USDC,
                WETH,
                fixture_amount_in("plain"),
                &quote_opts(sender()),
            )
            .await
            .expect_err(field);
        match error {
            Error::Abi(message) => assert!(message.contains(field), "{field}: {message}"),
            other => panic!("{field}: expected an Abi error, got {other:?}"),
        }
    }
}

#[test]
fn split_quote_needs_one_result_per_approval_step() {
    let results = |count: usize| SimulatedBlock {
        number: None,
        timestamp: None,
        calls: (0..count)
            .map(|_| SimulatedCallResult {
                success: true,
                return_data: Vec::new(),
                gas_used: 0,
                logs: Vec::new(),
                error: None,
            })
            .collect(),
    };
    let expected = |token_in: Address| ExpectedSplit {
        account: sender(),
        token_in,
        token_out: WETH,
        amount_in: fixture_amount_in("plain"),
        fee: None,
        block_number: None,
        block_time: None,
    };
    for (token_in, count) in [(USDC, 1), (USDC, 2), (ETH_SENTINEL, 2)] {
        match split_quote_from_simulation(router_address(), &results(count), &expected(token_in)) {
            Err(Error::Abi(message)) => assert!(message.contains("before the swap"), "{message}"),
            other => panic!("{token_in:#x} with {count} calls: {other:?}"),
        }
    }
}

#[tokio::test]
async fn quote_split_rejects_eth_input_answered_with_an_erc20_simulation() {
    let node = simulating_node(vec![fixtures()["plain"]["call"].clone()]);
    let error = router_on(&node)
        .quote_split_with(
            ETH_SENTINEL,
            USDC,
            fixture_amount_in("plain"),
            &quote_opts(sender()),
        )
        .await
        .unwrap_err();
    assert!(matches!(error, Error::Abi(_)), "got: {error:?}");
}

#[tokio::test]
async fn quote_split_rejects_a_repeated_split_in_one_call() {
    let mut swap = fixtures()["plain"]["call"].clone();
    let logs = swap["logs"].as_array().unwrap().clone();
    swap["logs"] = Value::Array([logs.clone(), logs].concat());
    swap["returnData"] = json!(format!("{:#066x}", fixture_return_value("plain") * 2));
    let node = erc20_quote_node(swap);
    let error = router_on(&node)
        .quote_split_with(
            USDC,
            WETH,
            fixture_amount_in("plain"),
            &quote_opts(sender()),
        )
        .await
        .unwrap_err();
    assert!(matches!(error, Error::Abi(_)), "got: {error:?}");
}

#[tokio::test]
async fn quote_split_requires_the_fee_event_iff_a_fee_was_requested() {
    let amount_in = fixture_amount_in("plain");
    let fee_opts = |recipient: Address| SplitQuoteOptions {
        frontend_fee: Some(FrontendFee { bps: 10, recipient }),
        ..quote_opts(sender())
    };
    let dead = parse_address(DEAD).unwrap();
    let cases = [
        ("fee requested, none charged", "plain", fee_opts(dead)),
        (
            "no fee requested, one charged",
            "with_fee",
            quote_opts(sender()),
        ),
        (
            "fee charged to another recipient",
            "with_fee",
            fee_opts(Address::repeat_byte(0x0b)),
        ),
    ];
    for (case, fixture, opts) in cases {
        let node = erc20_quote_node(fixtures()[fixture]["call"].clone());
        let error = router_on(&node)
            .quote_split_with(USDC, WETH, amount_in, &opts)
            .await
            .expect_err(case);
        assert!(matches!(error, Error::Abi(_)), "{case}: {error:?}");
    }
}

#[tokio::test]
async fn quote_split_accepts_a_requested_fee_that_floors_to_zero() {
    let mut swap = fixtures()["plain"]["call"].clone();
    let router = format!("{:#x}", router_address());
    let mut legs = 0;
    for log in swap["logs"].as_array_mut().unwrap() {
        if log["address"].as_str().unwrap().to_lowercase() == router {
            let data = log["data"].as_str().unwrap().to_string();
            log["data"] = json!(format!("{}{:064x}{}", &data[..66], 50, &data[130..]));
            legs += 1;
        }
    }
    assert_eq!(legs, 2);
    swap["returnData"] = json!(format!("{:#066x}", 100));
    for (bps, accepted) in [(99u16, true), (100u16, false)] {
        let node = erc20_quote_node(swap.clone());
        let result = router_on(&node)
            .quote_split_with(
                USDC,
                WETH,
                fixture_amount_in("plain"),
                &SplitQuoteOptions {
                    frontend_fee: Some(FrontendFee {
                        bps,
                        recipient: parse_address(DEAD).unwrap(),
                    }),
                    ..quote_opts(sender())
                },
            )
            .await;
        match (accepted, result) {
            (true, Ok(quote)) => assert_eq!(quote.amount_out, U256::from(100)),
            (false, Err(Error::Abi(message))) => {
                assert!(message.contains("no frontend fee"), "{message}")
            }
            (_, other) => panic!("bps {bps}: {other:?}"),
        }
    }
}

#[tokio::test]
async fn quote_split_rejects_a_fee_charged_before_the_legs() {
    let mut swap = fixtures()["with_fee"]["call"].clone();
    swap["logs"] = router_logs_in_order(&["F", "S1", "S2"]);
    let node = erc20_quote_node(swap);
    let error = router_on(&node)
        .quote_split_with(
            USDC,
            WETH,
            fixture_amount_in("with_fee"),
            &SplitQuoteOptions {
                frontend_fee: Some(fixture_fee()),
                ..quote_opts(sender())
            },
        )
        .await
        .unwrap_err();
    assert!(matches!(error, Error::Abi(_)), "got: {error:?}");
}

/// The fee fixture's swap result with its `FrontendFeeCharged` log changed
/// by `edit`.
fn with_fee_event(edit: impl Fn(&mut Value)) -> Value {
    let fee_topic = format!("{:#x}", abi::event_topic(abi::FRONTEND_FEE_CHARGED_EVENT));
    let mut swap = fixtures()["with_fee"]["call"].clone();
    let log = swap["logs"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|log| log["topics"][0] == fee_topic.as_str())
        .unwrap();
    edit(log);
    swap
}

fn topic_of(address: Address) -> Value {
    json!(format!("0x{:0>64}", hex::encode(address.as_bytes())))
}

#[tokio::test]
async fn quote_split_checks_the_fee_event_token_payer_and_amount() {
    let fee_opts = |bps: u16| SplitQuoteOptions {
        frontend_fee: Some(FrontendFee {
            bps,
            recipient: parse_address(DEAD).unwrap(),
        }),
        ..quote_opts(sender())
    };
    let amount = |delta: i64| {
        let fee = U256::from(FEE_AMOUNT);
        let fee = if delta < 0 {
            fee - U256::from(delta.unsigned_abs())
        } else {
            fee + U256::from(delta as u64)
        };
        json!(format!("{fee:#066x}"))
    };
    let other = Address::repeat_byte(0x0c);
    let cases: Vec<(&str, Value, u16)> = vec![
        (
            "token",
            with_fee_event(|log| log["topics"][2] = topic_of(other)),
            10,
        ),
        (
            "payer",
            with_fee_event(|log| log["topics"][3] = topic_of(other)),
            10,
        ),
        ("amount", with_fee_event(|log| log["data"] = amount(1)), 10),
        ("amount", with_fee_event(|log| log["data"] = amount(-1)), 10),
        ("amount", fixtures()["with_fee"]["call"].clone(), 11),
    ];
    for (field, swap, bps) in cases {
        let node = erc20_quote_node(swap);
        let error = router_on(&node)
            .quote_split_with(USDC, WETH, fixture_amount_in("with_fee"), &fee_opts(bps))
            .await
            .expect_err(field);
        match error {
            Error::Abi(message) => assert!(message.contains(field), "{field}: {message}"),
            other => panic!("{field}: expected an Abi error, got {other:?}"),
        }
    }
}

#[tokio::test]
async fn quote_split_rejects_a_zero_fee_event() {
    let mut swap = with_fee_event(|log| log["data"] = json!(format!("{:#066x}", 0)));
    let router = format!("{:#x}", router_address());
    let swapped = format!("{:#x}", abi::event_topic(abi::SWAPPED_EVENT));
    for log in swap["logs"].as_array_mut().unwrap() {
        if log["address"].as_str().unwrap().to_lowercase() == router
            && log["topics"][0] == swapped.as_str()
        {
            let data = log["data"].as_str().unwrap().to_string();
            log["data"] = json!(format!("{}{:064x}{}", &data[..66], 50, &data[130..]));
        }
    }
    swap["returnData"] = json!(format!("{:#066x}", 100));
    let node = erc20_quote_node(swap);
    let error = router_on(&node)
        .quote_split_with(
            USDC,
            WETH,
            fixture_amount_in("with_fee"),
            &SplitQuoteOptions {
                frontend_fee: Some(FrontendFee {
                    bps: 99,
                    recipient: parse_address(DEAD).unwrap(),
                }),
                ..quote_opts(sender())
            },
        )
        .await
        .unwrap_err();
    match error {
        Error::Abi(message) => assert!(message.contains("zero frontend fee"), "{message}"),
        other => panic!("expected an Abi error, got {other:?}"),
    }
}

#[tokio::test]
async fn quote_split_without_a_fee_requires_the_return_value_to_equal_the_legs() {
    for delta in [-1i64, 1] {
        let mut swap = fixtures()["plain"]["call"].clone();
        let value = fixture_return_value("plain");
        let value = if delta < 0 { value - 1 } else { value + 1 };
        swap["returnData"] = json!(format!("{value:#066x}"));
        let node = erc20_quote_node(swap);
        let error = router_on(&node)
            .quote_split_with(
                USDC,
                WETH,
                fixture_amount_in("plain"),
                &quote_opts(sender()),
            )
            .await
            .expect_err("plain return value off the legs' sum");
        assert!(matches!(error, Error::Abi(_)), "{delta}: {error:?}");
    }
}

#[tokio::test]
async fn quote_split_with_a_fee_into_eth_requires_the_exact_net() {
    let eth_out = |return_value: U256| {
        let mut swap =
            with_address_replaced(fixtures()["with_fee"]["call"].clone(), WETH, ETH_SENTINEL);
        swap["returnData"] = json!(format!("{return_value:#066x}"));
        swap
    };
    let net = fixture_return_value("with_fee");
    let opts = SplitQuoteOptions {
        frontend_fee: Some(fixture_fee()),
        ..quote_opts(sender())
    };

    let node = erc20_quote_node(eth_out(net));
    let quote = router_on(&node)
        .quote_split_with(USDC, ETH_SENTINEL, fixture_amount_in("with_fee"), &opts)
        .await
        .unwrap();
    assert_eq!(quote.amount_out, net);

    let node = erc20_quote_node(eth_out(net - 1_000));
    let error = router_on(&node)
        .quote_split_with(USDC, ETH_SENTINEL, fixture_amount_in("with_fee"), &opts)
        .await
        .unwrap_err();
    assert!(matches!(error, Error::Abi(_)), "got: {error:?}");
}

#[tokio::test]
async fn quote_split_accepts_a_return_value_below_the_emitted_net() {
    let mut swap = fixtures()["with_fee"]["call"].clone();
    let measured = fixture_return_value("with_fee") - 1_000;
    swap["returnData"] = json!(format!("{measured:#066x}"));
    let node = erc20_quote_node(swap);
    let quote = router_on(&node)
        .quote_split_with(
            USDC,
            WETH,
            fixture_amount_in("with_fee"),
            &SplitQuoteOptions {
                frontend_fee: Some(fixture_fee()),
                ..quote_opts(sender())
            },
        )
        .await
        .unwrap();
    assert_eq!(quote.amount_out, measured);
}

/// `call` with every occurrence of `from` (as an address or a 32-byte word)
/// swapped for `to`.
fn with_address_replaced(call: Value, from: Address, to: Address) -> Value {
    let text = call
        .to_string()
        .replace(&hex::encode(from.as_bytes()), &hex::encode(to.as_bytes()));
    serde_json::from_str(&text).unwrap()
}

/// `eth_simulateV1` answering with block 0 numbered `number` and stamped
/// `timestamp` (each left out when `None`).
fn simulating_node_at(number: Option<u64>, timestamp: Option<u64>, calls: Vec<Value>) -> FakeNode {
    let mut block = json!({ "calls": calls });
    if let Some(number) = number {
        block["number"] = json!(format!("{number:#x}"));
    }
    if let Some(timestamp) = timestamp {
        block["timestamp"] = json!(format!("{timestamp:#x}"));
    }
    FakeNode::start(move |method, _| -> Reply {
        match method {
            "eth_simulateV1" => Ok(json!([block])),
            other => Err(json!({ "code": -32601, "message": format!("unexpected {other}") })),
        }
    })
}

fn titan_block_time() -> u64 {
    titan_snapshot().block_time_secs().unwrap()
}

#[tokio::test]
async fn quote_split_deadline_does_not_overflow_on_a_far_future_snapshot() {
    let node = erc20_quote_node(fixtures()["plain"]["call"].clone());
    let snapshot = OverridesSnapshot {
        slot: Some((u64::MAX - BEACON_GENESIS_TS) / SECS_PER_SLOT),
        ..titan_snapshot()
    };
    let block_time = snapshot.block_time_secs().unwrap();
    assert!(block_time > u64::MAX - 3600);

    let _ = router_on(&node)
        .quote_split_with(
            USDC,
            WETH,
            fixture_amount_in("plain"),
            &SplitQuoteOptions {
                overrides: QuoteOverrides::Snapshot(snapshot),
                account: Some(sender()),
                ..Default::default()
            },
        )
        .await;

    let (payload, _) = simulate_request(&node);
    let swap = payload["blockStateCalls"][0]["calls"][2]["data"]
        .as_str()
        .unwrap();
    let data = hex::decode(swap.trim_start_matches("0x")).unwrap();
    assert_eq!(word(&data, 5), U256::from(block_time) + U256::from(3600u64));
}

#[tokio::test]
async fn quote_split_reports_the_simulated_block_and_rejects_another_one() {
    let calls = || {
        vec![
            approve_result(),
            approve_result(),
            fixtures()["plain"]["call"].clone(),
        ]
    };
    let opts = || SplitQuoteOptions {
        overrides: QuoteOverrides::Snapshot(titan_snapshot()),
        account: Some(sender()),
        ..Default::default()
    };
    let amount_in = fixture_amount_in("plain");
    let time = titan_block_time();

    let node = simulating_node_at(Some(26_637_540), Some(time), calls());
    let quote = router_on(&node)
        .quote_split_with(USDC, WETH, amount_in, &opts())
        .await
        .unwrap();
    assert_eq!(quote.block_number, Some(26_637_540));

    for (case, number, timestamp) in [
        ("next block", Some(26_637_541), Some(time)),
        ("no block number", None, Some(time)),
        ("later timestamp", Some(26_637_540), Some(time + 12)),
        ("no timestamp", Some(26_637_540), None),
    ] {
        let node = simulating_node_at(number, timestamp, calls());
        let error = router_on(&node)
            .quote_split_with(USDC, WETH, amount_in, &opts())
            .await
            .expect_err(case);
        assert!(matches!(error, Error::Abi(_)), "{case}: {error:?}");
    }
}

/// A reverted call result, as the node reports one.
fn reverted_result(message: &str) -> Value {
    json!({
        "status": "0x0",
        "returnData": "0x",
        "gasUsed": "0x5208",
        "logs": [],
        "error": { "code": 3, "message": message },
    })
}

#[tokio::test]
async fn quote_split_requires_both_approvals_to_succeed() {
    let ok = approve_result;
    let swap = || fixtures()["plain"]["call"].clone();
    let returned_false = json!({
        "status": "0x1",
        "returnData": format!("{:#066x}", 0),
        "gasUsed": "0xb4e2",
        "logs": [],
    });
    let cases = [
        (
            "approve(router, 0)",
            vec![reverted_result("execution reverted"), ok(), swap()],
        ),
        (
            "approve(router, amount_in)",
            vec![ok(), reverted_result("execution reverted"), swap()],
        ),
        (
            "approve(router, amount_in)",
            vec![ok(), returned_false, swap()],
        ),
    ];
    for (step, calls) in cases {
        let node = simulating_node(calls);
        let error = router_on(&node)
            .quote_split_with(
                USDC,
                WETH,
                fixture_amount_in("plain"),
                &quote_opts(sender()),
            )
            .await
            .expect_err(step);
        assert!(error.to_string().contains(step), "{step}: {error}");
    }
}

#[tokio::test]
async fn quote_split_accepts_an_approval_without_return_data() {
    let usdt_approve =
        json!({ "status": "0x1", "returnData": "0x", "gasUsed": "0xb4e2", "logs": [] });
    let node = simulating_node(vec![
        usdt_approve.clone(),
        usdt_approve,
        fixtures()["plain"]["call"].clone(),
    ]);
    let quote = router_on(&node)
        .quote_split_with(
            USDC,
            WETH,
            fixture_amount_in("plain"),
            &quote_opts(sender()),
        )
        .await
        .unwrap();
    assert_eq!(quote.amount_out, fixture_return_value("plain"));
}
