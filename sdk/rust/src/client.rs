//! Thin wrapper around rex/ethrex's `EthClient` for reading from and writing
//! to contracts. This module owns the JSON-RPC transport, including
//! `eth_call` simulations with state and block overrides (rex's
//! `StateOverrideSet`/`BlockOverrideSet`); ABI encoding/decoding lives in
//! `router::abi` on ethrex's calldata codec.
//!
//! Calls go through rex's `call_with_overrides`, which flattens revert data
//! into its error string — [`parse_call_error`] recovers the payload from the
//! `" (data: 0x…)"` suffix so reverts still decode into named contract errors.
//!
//! Multi-call simulations go out as raw `eth_simulateV1` requests, with the
//! override sets serialized exactly as `call_with_overrides` does.

use std::{str::FromStr, sync::Arc};

use ethrex_common::{Address, H256, U256, types::TxType};
use ethrex_l2_rpc::signer::{LocalSigner, Signer};
use ethrex_l2_sdk::{build_generic_tx, send_generic_transaction};
use ethrex_rpc::clients::eth::errors::RpcRequestError;
use ethrex_rpc::types::receipt::RpcLogInfo;
use ethrex_rpc::utils::{RpcRequest, RpcResponse};
use ethrex_rpc::{EthClient, clients::EthClientError, clients::Overrides};
use rex_sdk::client::eth::call_with_overrides;
use secp256k1::SecretKey;
use serde_json::{Value, json};

use crate::error::{Error, Result};
use crate::router::abi;

/// The receipt type returned by the transport (re-exported from ethrex).
pub use ethrex_rpc::types::receipt::RpcReceipt as TransactionReceipt;
/// State and block override sets for `eth_call` (re-exported from rex).
pub use rex_sdk::client::eth::{AccountOverride, BlockOverrideSet, StateOverrideSet};

/// Receipt polling: 2s between attempts inside rex's helper.
const RECEIPT_MAX_RETRIES: u64 = 60;

/// Optional context for `eth_call` simulations.
#[derive(Debug, Clone, Default)]
pub struct CallOverrides {
    /// State overrides applied to the call (third RPC parameter).
    pub state: Option<StateOverrideSet>,
    /// Block overrides applied to the call (fourth RPC parameter), e.g. a
    /// pinned `number`/`time`.
    pub block: Option<BlockOverrideSet>,
}

/// Hardcoded gas limit (gas units) for a given on-chain function signature.
///
/// [`ContractClient::send`] attaches this value directly to the transaction,
/// skipping gas estimation entirely — estimation under-shoots when execution
/// takes a heavier branch than it simulated (e.g. a cheap venue fill estimated,
/// but the ~2x-costlier Uniswap fallback executed). Signatures with no entry
/// return `None` and are estimated by the node as usual.
///
/// The tiers reflect how much quoting each entrypoint does (none → all venues).
/// Values are a worst-case bound plus 15% headroom, measured against the live
/// 12-venue whitelist with Titan's pAMM state: every venue's costliest quote (the
/// all-venue tiers), plus the costliest execution path (a venue under-fills, then
/// the Uniswap fallback runs), plus the fee skim, scaled for 63/64 gas
/// forwarding. Metric dominates (~1.1M gas per quote, ~1.3M per swap). Every
/// venue added to the whitelist adds its quote cost to the all-venue tiers.
///
/// The split entries cannot be bounded that way: split planning gas grows with
/// the order size, so no fixed limit covers every order. They are the most gas
/// a split needed in repeated runs against the live 14-venue whitelist with
/// Titan's pAMM state (~6.3M, a $1M USDC↔WETH order), scaled for 63/64
/// forwarding, plus 15% headroom. Larger orders need more ($2.5M took
/// 7.7M–23M): pass an explicit gas limit for them.
fn gas_limit_for(signature: &str) -> Option<u64> {
    Some(match signature {
        abi::SWAP => 4_500_000,
        abi::SWAP_WITH_FEE => 4_700_000,
        abi::SWAP_VIA_SELECTED_VENUES => 4_500_000,
        abi::SWAP_VIA_SELECTED_VENUES_WITH_FEE => 4_700_000,
        abi::SWAP_VIA_VENUE => 2_100_000,
        abi::SWAP_VIA_VENUE_WITH_FEE => 2_200_000,
        abi::SWAP_SPLIT => 7_400_000,
        abi::SWAP_SPLIT_WITH_FEE => 7_500_000,
        _ => return None,
    })
}

/// The gas limit [`ContractClient::send`] attaches: an explicit limit wins,
/// else the per-function default ([`gas_limit_for`]), else `None` (the node
/// estimates).
pub(crate) fn resolve_gas_limit(signature: &str, explicit: Option<u64>) -> Option<u64> {
    explicit.or_else(|| gas_limit_for(signature))
}

/// One call of a simulated block (`eth_simulateV1`).
#[derive(Debug, Clone)]
pub(crate) struct SimulatedCall {
    pub from: Address,
    pub to: Address,
    pub data: Vec<u8>,
    /// Attached ETH; omitted from the request when `None`.
    pub value: Option<U256>,
}

/// Outcome of one simulated call.
#[derive(Debug)]
pub(crate) struct SimulatedCallResult {
    pub success: bool,
    pub return_data: Vec<u8>,
    pub gas_used: u64,
    /// Logs emitted by the call; empty for failed calls.
    pub logs: Vec<RpcLogInfo>,
    /// The node's `error` object of a failed call: message and revert payload.
    pub error: Option<(String, Option<Vec<u8>>)>,
}

impl SimulatedCallResult {
    /// A failed call as [`Error::Revert`]. Nodes put the revert payload in
    /// `error.data` and may leave `returnData` empty, so prefer the former.
    pub fn revert_error(&self) -> Error {
        let (message, data) = match &self.error {
            Some((message, data)) => (message.clone(), data.clone()),
            None => ("execution failed".to_string(), None),
        };
        let data =
            data.or_else(|| (!self.return_data.is_empty()).then(|| self.return_data.clone()));
        Error::Revert { message, data }
    }
}

/// JSON-RPC contract client. Construct read-only with [`ContractClient::connect`]
/// or signing with [`ContractClient::connect_with_signer`].
#[derive(Clone)]
pub struct ContractClient {
    client: Arc<EthClient>,
    signer: Option<Signer>,
}

impl ContractClient {
    /// Read-only client (quotes and views work; sends don't).
    pub fn connect(rpc_url: &str) -> Result<Self> {
        Ok(Self {
            client: Self::eth_client(rpc_url)?,
            signer: None,
        })
    }

    /// Signing client from a 0x-prefixed private key.
    pub fn connect_with_signer(rpc_url: &str, private_key: &str) -> Result<Self> {
        let key = SecretKey::from_str(private_key.trim_start_matches("0x"))
            .map_err(|e| Error::InvalidInput(format!("invalid private key: {e}")))?;
        Ok(Self {
            client: Self::eth_client(rpc_url)?,
            signer: Some(LocalSigner::new(key).into()),
        })
    }

    fn eth_client(rpc_url: &str) -> Result<Arc<EthClient>> {
        let url = rpc_url
            .parse()
            .map_err(|e| Error::InvalidInput(format!("invalid RPC url: {e}")))?;
        Ok(Arc::new(EthClient::new(url)?))
    }

    /// The underlying ethrex client, for anything not wrapped here.
    pub fn eth(&self) -> &EthClient {
        &self.client
    }

    /// Address of the configured signer, if any.
    pub fn signer_address(&self) -> Option<Address> {
        self.signer.as_ref().map(|s| s.address())
    }

    /// Simulate a call via `eth_call` and return its raw return data, with
    /// optional state and block overrides. Useful for nonpayable functions
    /// that are effectively queries (e.g. on-chain quotes).
    pub async fn call(
        &self,
        to: Address,
        calldata: Vec<u8>,
        overrides: &CallOverrides,
    ) -> Result<Vec<u8>> {
        let tx_overrides = Overrides {
            from: self.signer_address(),
            ..Default::default()
        };
        // Borrow the caller's override sets directly — cloning would deep-copy
        // the merged slot-diff map on every call. Empty defaults are cheap
        // (no heap allocation) and only used when an override is absent.
        let default_state = StateOverrideSet::default();
        let default_block = BlockOverrideSet::default();
        let state = overrides.state.as_ref().unwrap_or(&default_state);
        let block = overrides.block.as_ref().unwrap_or(&default_block);

        let raw = call_with_overrides(
            &self.client,
            to,
            calldata.into(),
            tx_overrides,
            state,
            block,
        )
        .await
        .map_err(parse_call_error)?;

        hex::decode(raw.trim_start_matches("0x"))
            .map_err(|e| Error::Abi(format!("eth_call returned invalid hex: {e}")))
    }

    /// Sign and send a contract call as an EIP-1559 transaction (nonce filled
    /// by the node). Returns the transaction hash.
    ///
    /// Gas limit precedence: an explicit `gas_limit`, else the per-function
    /// default keyed on `signature` ([`gas_limit_for`]), else the node's
    /// estimation. Passing a limit skips estimation, which can under-shoot the
    /// executed branch.
    pub async fn send(
        &self,
        to: Address,
        signature: &str,
        calldata: Vec<u8>,
        value: Option<U256>,
        gas_limit: Option<u64>,
    ) -> Result<H256> {
        let signer = self.signer.as_ref().ok_or_else(|| {
            Error::InvalidInput(
                "ContractClient was created without a signer; sends are unavailable".into(),
            )
        })?;

        let overrides = Overrides {
            from: Some(signer.address()),
            value,
            gas_limit: resolve_gas_limit(signature, gas_limit),
            ..Default::default()
        };
        let tx = build_generic_tx(
            &self.client,
            TxType::EIP1559,
            to,
            signer.address(),
            calldata.into(),
            overrides,
        )
        .await?;
        Ok(send_generic_transaction(&self.client, tx, signer).await?)
    }

    /// Wait until a transaction is mined and return its receipt.
    pub async fn wait_for_transaction(&self, hash: H256) -> Result<TransactionReceipt> {
        let receipt =
            rex_sdk::wait_for_transaction_receipt(hash, &self.client, RECEIPT_MAX_RETRIES, true)
                .await?;
        Ok(receipt)
    }

    /// Simulate `calls` in order, as one block on top of `base_block`
    /// (`latest` when `None`), via `eth_simulateV1` with `validation: false`
    /// (no nonce, fee, or gas price checks). Returns one result per call.
    pub(crate) async fn simulate(
        &self,
        calls: &[SimulatedCall],
        overrides: &CallOverrides,
        base_block: Option<u64>,
    ) -> Result<Vec<SimulatedCallResult>> {
        let response = self
            .client
            .send_request(simulate_request(calls, overrides, base_block))
            .await?;
        parse_simulate_response(response, calls.len())
    }

    /// The destination and calldata of a transaction
    /// (`eth_getTransactionByHash`). Fails if the node does not know it.
    pub(crate) async fn transaction_call(&self, hash: H256) -> Result<(Option<Address>, Vec<u8>)> {
        let request = RpcRequest::new(
            "eth_getTransactionByHash",
            Some(vec![json!(format!("{hash:#x}"))]),
        );
        let transaction: Value = self.client.send_request_parsed(request).await?;
        parse_transaction_call(hash, &transaction)
    }
}

/// Read `to` (null for a contract creation) and `input` from an
/// `eth_getTransactionByHash` result.
fn parse_transaction_call(hash: H256, transaction: &Value) -> Result<(Option<Address>, Vec<u8>)> {
    if transaction.is_null() {
        return Err(Error::Client(EthClientError::Custom(format!(
            "transaction {hash:#x} not found"
        ))));
    }
    let malformed = |what: &str| Error::Abi(format!("transaction {hash:#x}: {what}"));
    let to = match &transaction["to"] {
        Value::Null => None,
        Value::String(text) => Some(
            Address::from_str(text.trim_start_matches("0x"))
                .map_err(|e| malformed(&format!("invalid `to`: {e}")))?,
        ),
        _ => return Err(malformed("non-string `to`")),
    };
    let input = transaction["input"]
        .as_str()
        .and_then(|text| text.strip_prefix("0x"))
        .ok_or_else(|| malformed("missing or non-hex `input`"))?;
    let input = hex::decode(input).map_err(|e| malformed(&format!("invalid `input`: {e}")))?;
    Ok((to, input))
}

const SIMULATE_METHOD: &str = "eth_simulateV1";
/// JSON-RPC "method not found".
const METHOD_NOT_FOUND: i32 = -32601;

/// Build the `eth_simulateV1` request: one block holding `calls` on top of
/// `base_block` (`latest` when `None`), with the override sets attached only
/// when non-empty (as `call_with_overrides` does).
fn simulate_request(
    calls: &[SimulatedCall],
    overrides: &CallOverrides,
    base_block: Option<u64>,
) -> RpcRequest {
    let calls: Vec<Value> = calls
        .iter()
        .map(|call| {
            let mut entry = json!({
                "from": format!("{:#x}", call.from),
                "to": format!("{:#x}", call.to),
                "data": format!("0x{}", hex::encode(&call.data)),
            });
            if let Some(value) = call.value {
                entry["value"] = json!(format!("{value:#x}"));
            }
            entry
        })
        .collect();

    let mut block = json!({ "calls": calls });
    if let Some(state) = overrides.state.as_ref().filter(|s| !s.is_empty()) {
        block["stateOverrides"] = state.to_rpc_value();
    }
    if let Some(block_overrides) = overrides.block.as_ref().filter(|b| !b.is_empty()) {
        block["blockOverrides"] = block_overrides.to_rpc_value();
    }
    let payload = json!({ "blockStateCalls": [block], "validation": false });
    let base_block = match base_block {
        Some(number) => json!(format!("{number:#x}")),
        None => json!("latest"),
    };
    RpcRequest::new(SIMULATE_METHOD, Some(vec![payload, base_block]))
}

/// Decode an `eth_simulateV1` response for a one-block request of
/// `expected_calls` calls. Every field the SDK reads is required: a malformed
/// result fails instead of defaulting.
fn parse_simulate_response(
    response: RpcResponse,
    expected_calls: usize,
) -> Result<Vec<SimulatedCallResult>> {
    let result = match response {
        RpcResponse::Success(success) => success.result,
        RpcResponse::Error(failure) if failure.error.code == METHOD_NOT_FOUND => {
            return Err(Error::Client(EthClientError::Custom(format!(
                "this RPC does not support {SIMULATE_METHOD}, which quote_split needs (node said: {})",
                failure.error.message
            ))));
        }
        RpcResponse::Error(failure) => {
            return Err(Error::Client(
                RpcRequestError::RPCError {
                    method: SIMULATE_METHOD.to_string(),
                    message: failure.error.message,
                    data: failure.error.data,
                }
                .into(),
            ));
        }
    };

    let malformed = |what: &str| Error::Abi(format!("{SIMULATE_METHOD} returned {what}"));
    let blocks = result
        .as_array()
        .ok_or_else(|| malformed("a non-array result"))?;
    let [block] = blocks.as_slice() else {
        return Err(malformed(&format!("{} blocks, expected 1", blocks.len())));
    };
    let calls = block["calls"]
        .as_array()
        .ok_or_else(|| malformed("a block without calls"))?;
    if calls.len() != expected_calls {
        return Err(malformed(&format!(
            "{} call results, expected {expected_calls}",
            calls.len()
        )));
    }
    calls.iter().map(parse_simulated_call).collect()
}

fn parse_simulated_call(call: &Value) -> Result<SimulatedCallResult> {
    let malformed = |what: &str| Error::Abi(format!("{SIMULATE_METHOD} call result: {what}"));
    let hex_field = |key: &str| -> Result<&str> {
        call[key]
            .as_str()
            .and_then(|text| text.strip_prefix("0x"))
            .ok_or_else(|| malformed(&format!("missing or non-hex `{key}`")))
    };
    let quantity = |key: &str| -> Result<u64> {
        u64::from_str_radix(hex_field(key)?, 16)
            .map_err(|e| malformed(&format!("invalid `{key}`: {e}")))
    };
    let bytes = |text: &str, key: &str| -> Result<Vec<u8>> {
        hex::decode(text).map_err(|e| malformed(&format!("invalid `{key}`: {e}")))
    };

    let success = match quantity("status")? {
        1 => true,
        0 => false,
        other => return Err(malformed(&format!("unknown status {other}"))),
    };
    let return_data = bytes(hex_field("returnData")?, "returnData")?;
    let gas_used = quantity("gasUsed")?;

    let logs = if success {
        serde_json::from_value(call["logs"].clone())
            .map_err(|e| malformed(&format!("invalid `logs`: {e}")))?
    } else {
        Vec::new()
    };

    let error = match call.get("error").filter(|e| !e.is_null()) {
        Some(error) => {
            let message = error["message"].as_str().unwrap_or("execution failed");
            let data = match error.get("data").and_then(Value::as_str) {
                Some(text) => Some(bytes(text.trim_start_matches("0x"), "error.data")?),
                None => None,
            };
            Some((message.to_string(), data))
        }
        None => None,
    };

    Ok(SimulatedCallResult {
        success,
        return_data,
        gas_used,
        logs,
        error,
    })
}

/// Re-shape `call_with_overrides` errors. rex reports `eth_call` RPC errors as
/// `Custom("eth_call rpc error: <message> (data: 0x…)")`, with the revert
/// payload interpolated into the string — recover it so callers can decode
/// named contract errors. Parsing is coupled to rex's format string; if it
/// stops matching, errors degrade to undecoded messages, never wrong data.
fn parse_call_error(error: EthClientError) -> Error {
    let EthClientError::Custom(text) = &error else {
        return Error::Client(error);
    };
    let Some(rest) = text.strip_prefix("eth_call rpc error: ") else {
        return Error::Client(error);
    };

    if let Some((message, suffix)) = rest.rsplit_once(" (data: 0x")
        && let Some(data) = suffix
            .strip_suffix(')')
            .and_then(|hex_data| hex::decode(hex_data).ok())
    {
        return Error::Revert {
            message: message.to_string(),
            data: Some(data),
        };
    }
    Error::Revert {
        message: rest.to_string(),
        data: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_swaps_get_their_own_gas_limits_and_an_explicit_limit_wins() {
        assert_eq!(resolve_gas_limit(abi::SWAP_SPLIT, None), Some(7_400_000));
        assert_eq!(
            resolve_gas_limit(abi::SWAP_SPLIT_WITH_FEE, None),
            Some(7_500_000)
        );
        assert_eq!(
            resolve_gas_limit(abi::SWAP_SPLIT, Some(1_234_567)),
            Some(1_234_567)
        );
        assert_eq!(resolve_gas_limit(abi::ERC20_APPROVE, None), None);
    }
}
