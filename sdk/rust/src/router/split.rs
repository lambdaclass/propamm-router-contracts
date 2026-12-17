//! Split (multi-leg) swaps: `swapSplitV1` / `swapSplitWithFeeV1`.
//!
//! The router plans the split on-chain at execution: it probes every
//! whitelisted venue, places up to `MAX_LEGS` propAMM legs and sends any
//! remainder (plus the input of any leg that fails) to Uniswap V3 as one
//! coalesced leg. Each executed leg emits one router `Swapped` event, the
//! Uniswap remainder last.

use std::time::{SystemTime, UNIX_EPOCH};

use ethrex_common::{Address, H256, U256};

use super::{
    FeeCharged, FeeEvent, FrontendFee, PropAmmRouter, QuoteOverrides, RouterSwapLogs, SwapParams,
    SwappedEvent, abi, decode_revert, decode_swap_logs, encode, validate_fee,
};
use crate::client::{CallOverrides, SimulatedBlock, SimulatedCall, TransactionReceipt};
use crate::common::helpers::BPS_DENOMINATOR;
use crate::common::tokens::ETH_SENTINEL;
use crate::error::{Error, Result};
use abi::Value;

/// How far past the simulated block time a quote's swap deadline sits.
const QUOTE_DEADLINE_SECS: u64 = 3600;

/// The calls an ERC-20 quote simulates before the swap, in order.
const APPROVAL_STEPS: [&str; 2] = ["approve(router, 0)", "approve(router, amount_in)"];

/// Per-split-swap options; `Default` mirrors the plain
/// [`PropAmmRouter::swap_split`]. There is no venue restriction: a split
/// always plans over the whole whitelist.
#[derive(Debug, Clone, Default)]
pub struct SplitSwapOptions {
    /// Optional frontend fee skimmed from the output. When present the swap
    /// is routed through `swapSplitWithFeeV1`; `bps` must be in
    /// [1, [`super::MAX_FEE_BPS`]] and the recipient non-zero (validated
    /// before sending).
    pub frontend_fee: Option<FrontendFee>,
    /// Explicit gas limit (gas units) for the transaction. Overrides the
    /// hardcoded per-function default.
    pub gas_limit: Option<u64>,
}

/// One executed leg of a split swap (one router `Swapped` event).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SplitLeg {
    /// The leg's market maker: a whitelisted venue, or the Uniswap fallback
    /// router for the remainder leg.
    pub venue: Address,
    pub amount_in: U256,
    /// Gross output of the leg, before any frontend fee.
    pub amount_out: U256,
}

/// Decoded outcome of a mined split swap.
#[derive(Debug)]
pub struct SplitSwapResult {
    pub hash: H256,
    pub receipt: TransactionReceipt,
    /// Total input across the legs.
    pub amount_in: U256,
    /// The legs' gross output minus the frontend fee, as emitted. For a fee
    /// split whose output token takes a cut on transfer the recipient
    /// receives less: the router measures that amount but does not emit it.
    pub amount_out: U256,
    /// Executed legs, in execution order (the Uniswap remainder last).
    pub legs: Vec<SplitLeg>,
    pub recipient: Address,
    /// Present when the swap charged a frontend fee (`FrontendFeeCharged`).
    pub fee: Option<FeeCharged>,
}

/// Per-call options for [`PropAmmRouter::quote_split_with`]; `Default`
/// mirrors the plain [`PropAmmRouter::quote_split`].
#[derive(Default)]
pub struct SplitQuoteOptions {
    pub overrides: QuoteOverrides,
    /// Skip injecting the Bebop default slot when no Bebop entry is present.
    pub skip_bebop_default: bool,
    /// The simulated sender, which must hold `amount_in` of `token_in`.
    /// Defaults to the client's signer.
    pub account: Option<Address>,
    /// Simulate `swapSplitWithFeeV1` with this fee (validated like
    /// [`SplitSwapOptions::frontend_fee`]).
    pub frontend_fee: Option<FrontendFee>,
}

/// Result of a simulated split swap.
#[derive(Debug, Clone)]
pub struct SplitQuote {
    /// The swap's return value: what the recipient would receive, net of
    /// the fee when one is set.
    pub amount_out: U256,
    /// The legs the router planned for the simulated block, in order.
    pub legs: Vec<SplitLeg>,
    /// Gas the simulated swap call used.
    pub gas_used: u64,
    /// The simulated block's number as the node reported it, when the quote
    /// applied pAMM overrides.
    pub block_number: Option<u64>,
}

impl PropAmmRouter {
    /// Split one exact-input swap across the whitelisted venues
    /// (`swapSplitV1`). The router plans the legs on-chain at execution;
    /// `params.amount_out_min` bounds the total output and is the only
    /// protection for the Uniswap remainder, so set it tight.
    pub async fn swap_split(&self, params: &SwapParams) -> Result<H256> {
        self.swap_split_with(params, &SplitSwapOptions::default())
            .await
    }

    /// [`Self::swap_split`] with explicit per-call options:
    /// `opts.frontend_fee` routes the call through `swapSplitWithFeeV1`, and
    /// `params.amount_out_min` is then the net minimum after the fee.
    pub async fn swap_split_with(
        &self,
        params: &SwapParams,
        opts: &SplitSwapOptions,
    ) -> Result<H256> {
        let call = split_swap_call(params, opts.frontend_fee.as_ref())?;
        self.client
            .send(
                self.address,
                call.signature,
                call.calldata,
                call.value,
                opts.gas_limit,
            )
            .await
    }

    /// Same as [`Self::swap_split`], but waits for the receipt and decodes
    /// the result.
    pub async fn swap_split_and_wait(&self, params: &SwapParams) -> Result<SplitSwapResult> {
        self.wait_for_split_swap(self.swap_split(params).await?)
            .await
    }

    /// Same as [`Self::swap_split_with`], but waits for the receipt and
    /// decodes the result.
    pub async fn swap_split_and_wait_with(
        &self,
        params: &SwapParams,
        opts: &SplitSwapOptions,
    ) -> Result<SplitSwapResult> {
        self.wait_for_split_swap(self.swap_split_with(params, opts).await?)
            .await
    }

    /// Wait until a split swap is mined and decode every leg from the
    /// router's `Swapped` events (plus `FrontendFeeCharged`, when present).
    /// Fails if the transaction reverted, emitted no `Swapped` event, charged
    /// a fee before a `Swapped` (a regular fee swap), charged more than one
    /// fee, or has legs that disagree on sender, tokens or recipient. It
    /// expects a transaction that executed exactly one split: several router
    /// swaps by the same sender for the same pair and recipient in one
    /// transaction (e.g. batched by a wallet contract) cannot be separated,
    /// and are reported as one.
    pub async fn wait_for_split_swap(&self, hash: H256) -> Result<SplitSwapResult> {
        let receipt = self.client.wait_for_transaction(hash).await?;
        if !receipt.receipt.status {
            return Err(Error::TransactionReverted {
                hash,
                receipt: Box::new(receipt),
            });
        }

        let logs = decode_swap_logs(self.address, receipt.logs.iter().map(|log| &log.log))?;
        if logs.swaps.is_empty() {
            return Err(Error::MissingEvent {
                hash,
                event: "Swapped",
            });
        }
        let totals = split_totals(&logs)?;

        Ok(SplitSwapResult {
            hash,
            receipt,
            amount_in: totals.amount_in,
            amount_out: totals.amount_out,
            legs: legs_of(&logs.swaps),
            recipient: totals.recipient,
            fee: logs.fee.as_ref().map(FeeEvent::charged),
        })
    }

    /// Quote a split swap by simulating it. There is no on-chain split
    /// quote: this sends the approvals and the swap itself through
    /// `eth_simulateV1`, so the RPC must support that method and the
    /// account (the signer by default) must hold `amount_in` of `token_in`.
    pub async fn quote_split(
        &self,
        token_in: Address,
        token_out: Address,
        amount_in: U256,
    ) -> Result<SplitQuote> {
        self.quote_split_with(
            token_in,
            token_out,
            amount_in,
            &SplitQuoteOptions::default(),
        )
        .await
    }

    /// [`Self::quote_split`] with explicit per-call options.
    ///
    /// The simulation is one block. With pAMM overrides it carries their
    /// state plus block number and time, exactly like [`Self::quote`], and
    /// builds on the snapshot block's parent (the state the overrides were
    /// computed against); without them it builds on `latest`. The quote
    /// reflects that one block: the router plans again at execution, so the
    /// legs can differ. It simulates a swap entrypoint, so unlike
    /// [`Self::quote`] it fails with `EnforcedPause()` while the router is
    /// paused.
    pub async fn quote_split_with(
        &self,
        token_in: Address,
        token_out: Address,
        amount_in: U256,
        opts: &SplitQuoteOptions,
    ) -> Result<SplitQuote> {
        let (account, calls, overrides) = self
            .split_simulation(token_in, token_out, amount_in, opts)
            .await?;
        let block_number = overrides.block.as_ref().and_then(|block| block.number);
        let block_time = overrides.block.as_ref().and_then(|block| block.time);
        // eth_simulateV1 only simulates blocks above its base block, so
        // `latest` breaks once the node has imported the snapshot's block.
        let base_block = match block_number {
            Some(0) => {
                return Err(Error::Overrides(
                    "snapshot block number 0 has no parent to simulate on".into(),
                ));
            }
            Some(number) => Some(number - 1),
            None => None,
        };
        let simulated = self.client.simulate(&calls, &overrides, base_block).await?;
        split_quote_from_simulation(
            self.address,
            &simulated,
            &ExpectedSplit {
                account,
                token_in,
                token_out,
                amount_in,
                fee: opts.frontend_fee,
                block_number,
                block_time,
            },
        )
    }

    /// The calls and overrides a split quote simulates: for ERC-20 input
    /// `approve(router, 0)` (USDT rejects a non-zero to non-zero approval),
    /// `approve(router, amount_in)`, then the swap; for ETH input only the
    /// swap, carrying `amount_in` as value.
    async fn split_simulation(
        &self,
        token_in: Address,
        token_out: Address,
        amount_in: U256,
        opts: &SplitQuoteOptions,
    ) -> Result<(Address, Vec<SimulatedCall>, CallOverrides)> {
        let account = opts
            .account
            .or_else(|| self.client.signer_address())
            .ok_or_else(|| {
                Error::InvalidInput(
                    "quote_split needs an account to simulate from: set \
                     SplitQuoteOptions::account or use a signing client"
                        .into(),
                )
            })?;
        let overrides = self
            .resolve_overrides(&opts.overrides, opts.skip_bebop_default)
            .await?;

        let block_time = match overrides.block.as_ref().and_then(|block| block.time) {
            Some(time) => time,
            None => unix_now()?,
        };
        let params = SwapParams {
            token_in,
            token_out,
            amount_in,
            amount_out_min: U256::zero(),
            recipient: account,
            deadline: U256::from(block_time) + U256::from(QUOTE_DEADLINE_SECS),
        };
        let swap = split_swap_call(&params, opts.frontend_fee.as_ref())?;

        let mut calls = Vec::with_capacity(3);
        if token_in != ETH_SENTINEL {
            for allowance in [U256::zero(), amount_in] {
                calls.push(SimulatedCall {
                    from: account,
                    to: token_in,
                    data: encode(
                        abi::ERC20_APPROVE,
                        &[Value::Address(self.address), Value::Uint(allowance)],
                    )?,
                    value: None,
                });
            }
        }
        calls.push(SimulatedCall {
            from: account,
            to: self.address,
            data: swap.calldata,
            value: swap.value,
        });
        Ok((account, calls, overrides))
    }
}

/// A fully encoded split-swap call.
#[derive(Debug)]
pub(super) struct SplitSwapCall {
    pub signature: &'static str,
    pub calldata: Vec<u8>,
    /// `msg.value`: `amount_in` for native-ETH input, else none.
    pub value: Option<U256>,
}

/// Encode `swapSplitV1`, or `swapSplitWithFeeV1` when a (validated) fee is
/// given.
pub(super) fn split_swap_call(
    params: &SwapParams,
    fee: Option<&FrontendFee>,
) -> Result<SplitSwapCall> {
    let mut args = params.values();
    let signature = match fee {
        Some(fee) => {
            validate_fee(fee)?;
            args.push(fee.to_value());
            abi::SWAP_SPLIT_WITH_FEE
        }
        None => abi::SWAP_SPLIT,
    };
    Ok(SplitSwapCall {
        signature,
        calldata: encode(signature, &args)?,
        value: (params.token_in == ETH_SENTINEL).then_some(params.amount_in),
    })
}

/// The trade a split quote asked the node to simulate.
#[derive(Debug)]
pub(super) struct ExpectedSplit {
    pub account: Address,
    pub token_in: Address,
    pub token_out: Address,
    pub amount_in: U256,
    pub fee: Option<FrontendFee>,
    /// The overridden block number, when overrides applied.
    pub block_number: Option<u64>,
    /// The overridden block timestamp, when overrides applied.
    pub block_time: Option<u64>,
}

/// Decode a split quote from the simulated block. Every call must succeed:
/// a failed approval names its step, a failed swap (the last call) surfaces
/// as the router's named revert. The swap must be the requested trade, in
/// the requested block, charging exactly the fee the router computes. Its
/// return value must equal the legs' net output, except for a fee split into
/// an ERC-20, which returns the recipient's measured balance change and so
/// may fall short of it (a token with a transfer cut), never exceed it.
pub(super) fn split_quote_from_simulation(
    router: Address,
    simulated: &SimulatedBlock,
    expected: &ExpectedSplit,
) -> Result<SplitQuote> {
    let mismatch = |what: String| Error::Abi(format!("simulated split swap {what}"));
    let (swap, approvals) = simulated
        .calls
        .split_last()
        .ok_or_else(|| Error::Abi("split simulation returned no calls".into()))?;
    let steps: &[&str] = if expected.token_in == ETH_SENTINEL {
        &[]
    } else {
        &APPROVAL_STEPS
    };
    if approvals.len() != steps.len() {
        return Err(mismatch(format!(
            "has {} calls before the swap, expected {}",
            approvals.len(),
            steps.len()
        )));
    }
    for (step, approval) in steps.iter().zip(approvals) {
        let token = expected.token_in;
        if !approval.success {
            let (message, data) = approval.failure();
            return Err(Error::Revert {
                message: format!("simulated {step} on {token:#x} failed: {message}"),
                data,
            });
        }
        match approval.return_data.len() {
            0 => {}
            32 if U256::from_big_endian(&approval.return_data) == U256::one() => {}
            32 => {
                return Err(Error::Revert {
                    message: format!("simulated {step} on {token:#x} returned false"),
                    data: Some(approval.return_data.clone()),
                });
            }
            other => {
                return Err(Error::Abi(format!(
                    "simulated {step} on {token:#x} returned {other} bytes, expected a bool"
                )));
            }
        }
    }

    if !swap.success {
        return Err(decode_revert(swap.revert_error()));
    }
    if swap.return_data.len() != 32 {
        return Err(mismatch(format!(
            "returned {} bytes, expected one uint256",
            swap.return_data.len()
        )));
    }
    let amount_out = abi::as_u256(&abi::decode_values("uint256", &swap.return_data)?[0])?;

    let logs = decode_swap_logs(router, &swap.logs)?;
    if logs.swaps.is_empty() {
        return Err(mismatch("emitted no router Swapped event".into()));
    }
    let totals = split_totals(&logs)?;
    for (field, wanted, actual) in [
        ("sender", expected.account, totals.sender),
        ("tokenIn", expected.token_in, totals.token_in),
        ("tokenOut", expected.token_out, totals.token_out),
        ("recipient", expected.account, totals.recipient),
    ] {
        if actual != wanted {
            return Err(mismatch(format!(
                "has {field} {actual:#x}, expected {wanted:#x}"
            )));
        }
    }
    if totals.amount_in != expected.amount_in {
        return Err(mismatch(format!(
            "split {} of input, expected {}",
            totals.amount_in, expected.amount_in
        )));
    }
    let fee_amount = match expected.fee {
        Some(fee) => {
            totals
                .gross_out
                .checked_mul(U256::from(fee.bps))
                .ok_or_else(|| mismatch("has legs whose output overflows the fee".into()))?
                / U256::from(BPS_DENOMINATOR)
        }
        None => U256::zero(),
    };
    match (expected.fee, &logs.fee) {
        (None, None) => {}
        (None, Some(_)) => return Err(mismatch("charged an unrequested frontend fee".into())),
        // The router floors the fee and emits FrontendFeeCharged only when it is non-zero.
        (Some(_), None) if fee_amount.is_zero() => {}
        (Some(_), None) => return Err(mismatch("charged no frontend fee".into())),
        (Some(_), Some(fee)) if fee.amount.is_zero() => {
            return Err(mismatch("emitted a zero frontend fee".into()));
        }
        (Some(wanted), Some(fee)) => {
            for (field, wanted, actual) in [
                ("recipient", wanted.recipient, fee.recipient),
                ("token", expected.token_out, fee.token),
                ("payer", expected.account, fee.payer),
            ] {
                if actual != wanted {
                    return Err(mismatch(format!(
                        "charged its fee with {field} {actual:#x}, expected {wanted:#x}"
                    )));
                }
            }
            if fee.amount != fee_amount {
                return Err(mismatch(format!(
                    "charged a fee amount of {}, expected {fee_amount}",
                    fee.amount
                )));
            }
        }
    }
    let measured = expected.fee.is_some() && expected.token_out != ETH_SENTINEL;
    let net = totals.amount_out;
    if amount_out > net || (!measured && amount_out != net) {
        return Err(mismatch(format!(
            "returned {amount_out}, but its legs net {net}"
        )));
    }

    let block_number = match expected.block_number {
        Some(wanted) if simulated.number == Some(wanted) => Some(wanted),
        Some(wanted) => {
            return Err(mismatch(format!(
                "ran in block {:?}, expected {wanted}",
                simulated.number
            )));
        }
        None => None,
    };
    if let Some(wanted) = expected.block_time
        && simulated.timestamp != Some(wanted)
    {
        return Err(mismatch(format!(
            "ran at timestamp {:?}, expected {wanted}",
            simulated.timestamp
        )));
    }

    Ok(SplitQuote {
        amount_out,
        legs: legs_of(&logs.swaps),
        gas_used: swap.gas_used,
        block_number,
    })
}

fn legs_of(swaps: &[SwappedEvent]) -> Vec<SplitLeg> {
    swaps
        .iter()
        .map(|swap| SplitLeg {
            venue: swap.market_maker,
            amount_in: swap.amount_in,
            amount_out: swap.amount_out,
        })
        .collect()
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct SplitTotals {
    pub sender: Address,
    pub token_in: Address,
    pub token_out: Address,
    pub recipient: Address,
    pub amount_in: U256,
    /// The sum of the legs' outputs.
    pub gross_out: U256,
    /// The legs' gross output minus the fee.
    pub amount_out: U256,
}

/// Sum one split's legs: total input and gross output minus the fee. Every
/// leg must share the sender, tokens and recipient, and the fee, if any, must
/// come after every leg (a split charges it once, at the end; a regular fee
/// swap charges it before its `Swapped`).
pub(super) fn split_totals(logs: &RouterSwapLogs) -> Result<SplitTotals> {
    let swaps = &logs.swaps;
    let [first, ..] = swaps.as_slice() else {
        return Err(Error::Abi("split swap has no legs".into()));
    };
    if logs.fee.is_some() && logs.swaps_before_fee < swaps.len() {
        return Err(Error::Abi(
            "FrontendFeeCharged precedes a Swapped event: not a single split swap".into(),
        ));
    }
    let overflow = || Error::Abi("split swap leg amounts overflow uint256".into());

    let mut amount_in = U256::zero();
    let mut gross_out = U256::zero();
    for swap in swaps.iter() {
        for (field, expected, actual) in [
            ("sender", first.sender, swap.sender),
            ("tokenIn", first.token_in, swap.token_in),
            ("tokenOut", first.token_out, swap.token_out),
            ("recipient", first.recipient, swap.recipient),
        ] {
            if actual != expected {
                return Err(Error::Abi(format!(
                    "split swap legs disagree on {field} ({expected:#x} vs {actual:#x})"
                )));
            }
        }
        amount_in = amount_in.checked_add(swap.amount_in).ok_or_else(overflow)?;
        gross_out = gross_out
            .checked_add(swap.amount_out)
            .ok_or_else(overflow)?;
    }

    let fee_amount = logs.fee.as_ref().map_or(U256::zero(), |fee| fee.amount);
    let amount_out = gross_out.checked_sub(fee_amount).ok_or_else(|| {
        Error::Abi(format!(
            "frontend fee {fee_amount} exceeds the legs' gross output {gross_out}"
        ))
    })?;

    Ok(SplitTotals {
        sender: first.sender,
        token_in: first.token_in,
        token_out: first.token_out,
        recipient: first.recipient,
        amount_in,
        gross_out,
        amount_out,
    })
}

fn unix_now() -> Result<u64> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .map_err(|e| Error::InvalidInput(format!("system clock is before the unix epoch: {e}")))
}
