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
    FeeCharged, FrontendFee, PropAmmRouter, QuoteOverrides, RouterSwapLogs, SwapParams,
    SwappedEvent, abi, decode_revert, decode_swap_logs, encode, validate_fee,
};
use crate::client::{CallOverrides, SimulatedCall, SimulatedCallResult, TransactionReceipt};
use crate::common::tokens::ETH_SENTINEL;
use crate::error::{Error, Result};
use abi::Value;

/// How far past the simulated block time a quote's swap deadline sits.
const QUOTE_DEADLINE_SECS: u64 = 3600;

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
    /// Output delivered to the recipient: the legs' gross output minus the
    /// frontend fee.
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
    /// Output the recipient would receive (net of the fee when one is set).
    pub amount_out: U256,
    /// The legs the router planned for the simulated block, in order.
    pub legs: Vec<SplitLeg>,
    /// Gas the simulated swap call used.
    pub gas_used: u64,
    /// The overridden block number, when the quote applied pAMM overrides.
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
    /// Fails if the transaction reverted or emitted no `Swapped` event.
    pub async fn wait_for_split_swap(&self, hash: H256) -> Result<SplitSwapResult> {
        let receipt = self.client.wait_for_transaction(hash).await?;
        if !receipt.receipt.status {
            return Err(Error::TransactionReverted {
                hash,
                receipt: Box::new(receipt),
            });
        }

        let RouterSwapLogs { swaps, fee } =
            decode_swap_logs(self.address, receipt.logs.iter().map(|log| &log.log))?;
        if swaps.is_empty() {
            return Err(Error::MissingEvent {
                hash,
                event: "Swapped",
            });
        }
        let totals = split_totals(&swaps, fee.as_ref())?;

        Ok(SplitSwapResult {
            hash,
            receipt,
            amount_in: totals.amount_in,
            amount_out: totals.amount_out,
            legs: legs_of(&swaps),
            recipient: totals.recipient,
            fee,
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
    /// legs can differ.
    pub async fn quote_split_with(
        &self,
        token_in: Address,
        token_out: Address,
        amount_in: U256,
        opts: &SplitQuoteOptions,
    ) -> Result<SplitQuote> {
        let (calls, overrides) = self
            .split_simulation(token_in, token_out, amount_in, opts)
            .await?;
        let block_number = overrides.block.as_ref().and_then(|block| block.number);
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
        let results = self.client.simulate(&calls, &overrides, base_block).await?;
        split_quote_from_results(self.address, &results, block_number)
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
    ) -> Result<(Vec<SimulatedCall>, CallOverrides)> {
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
            deadline: U256::from(block_time + QUOTE_DEADLINE_SECS),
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
        Ok((calls, overrides))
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

/// Decode a split quote from the simulated calls: the swap is the last one.
/// A failed swap surfaces as the router's named revert, and the return value
/// must equal the legs' gross output minus the fee.
pub(super) fn split_quote_from_results(
    router: Address,
    results: &[SimulatedCallResult],
    block_number: Option<u64>,
) -> Result<SplitQuote> {
    let swap = results
        .last()
        .ok_or_else(|| Error::Abi("split simulation returned no calls".into()))?;
    if !swap.success {
        return Err(decode_revert(swap.revert_error()));
    }

    if swap.return_data.len() != 32 {
        return Err(Error::Abi(format!(
            "simulated split swap returned {} bytes, expected one uint256",
            swap.return_data.len()
        )));
    }
    let amount_out = abi::as_u256(&abi::decode_values("uint256", &swap.return_data)?[0])?;

    let RouterSwapLogs { swaps, fee } = decode_swap_logs(router, &swap.logs)?;
    if swaps.is_empty() {
        return Err(Error::Abi(
            "simulated split swap emitted no router Swapped event".into(),
        ));
    }
    let totals = split_totals(&swaps, fee.as_ref())?;
    if totals.amount_out != amount_out {
        return Err(Error::Abi(format!(
            "simulated split swap returned {amount_out}, but its legs net {}",
            totals.amount_out
        )));
    }

    Ok(SplitQuote {
        amount_out,
        legs: legs_of(&swaps),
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
    pub amount_in: U256,
    pub amount_out: U256,
    pub recipient: Address,
}

/// Sum a non-empty set of legs: total input, gross output minus the fee, and
/// the recipient. Every leg must share the sender, tokens, and recipient.
pub(super) fn split_totals(
    swaps: &[SwappedEvent],
    fee: Option<&FeeCharged>,
) -> Result<SplitTotals> {
    let [first, ..] = swaps else {
        return Err(Error::Abi("split swap has no legs".into()));
    };
    let overflow = || Error::Abi("split swap leg amounts overflow uint256".into());

    let mut amount_in = U256::zero();
    let mut gross_out = U256::zero();
    for swap in swaps {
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

    let fee_amount = fee.map_or(U256::zero(), |fee| fee.amount);
    let amount_out = gross_out.checked_sub(fee_amount).ok_or_else(|| {
        Error::Abi(format!(
            "frontend fee {fee_amount} exceeds the legs' gross output {gross_out}"
        ))
    })?;

    Ok(SplitTotals {
        amount_in,
        amount_out,
        recipient: first.recipient,
    })
}

fn unix_now() -> Result<u64> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .map_err(|e| Error::InvalidInput(format!("system clock is before the unix epoch: {e}")))
}
