/**
 * Typed bindings for the `PropAMMRouter` contract, built on the generic
 * `ContractClient` primitives. Method names drop the on-chain `V1` suffix:
 * `router.swap(...)` calls `swapV1`, and so on.
 */

import {
  BaseError,
  ContractFunctionRevertedError,
  MethodNotFoundRpcError,
  MethodNotSupportedRpcError,
  erc20Abi,
  getAbiItem,
  isAddressEqual,
  parseEventLogs,
  toFunctionSelector,
  zeroAddress,
  type AbiFunction,
  type Address,
  type Hash,
  type Hex,
  type Log,
  type StateOverride,
  type TransactionReceipt,
} from "viem";
import { propAmmRouterAbi } from "./abi.js";
import { ETH_SENTINEL } from "../common/tokens.js";
import { deadlineIn } from "../common/helpers.js";
import {
  BEACON_GENESIS_TS,
  OverridesWsSource,
  SECS_PER_SLOT,
  toStateOverride,
  type OverridesSnapshot,
  type OverridesSource,
} from "../overrides/index.js";
import { GAS_LIMIT_BY_FUNCTION, type ContractClient } from "../client.js";

/** Common parameters shared by every swap entrypoint. */
export interface SwapParams {
  /** Token being sold, or `ETH_SENTINEL` for native ETH. */
  tokenIn: Address;
  /** Token being bought, or `ETH_SENTINEL` for native ETH. */
  tokenOut: Address;
  /** Exact amount of `tokenIn` to sell, in atomic units. */
  amountIn: bigint;
  /** Minimum acceptable amount of `tokenOut` (net of the frontend fee, when one is passed). */
  amountOutMin: bigint;
  /** Address that receives `tokenOut`. */
  recipient: Address;
  /** Unix timestamp after which the swap is no longer valid (see `deadlineIn`). */
  deadline: bigint;
}

/** Frontend fee skimmed from a swap's output — pass via `SwapOptions.frontendFee`. */
export interface FrontendFee {
  bps: number;
  recipient: Address;
}

/** Result of an on-chain quote: best output and the venue that produced it. */
export interface Quote {
  amountOut: bigint;
  venue: Address;
}

export interface PropAmmRouterOptions {
  /**
   * Source of pAMM state overrides applied to quote simulations. Defaults to
   * a streaming `OverridesWsSource` (which connects lazily on first use).
   */
  overrides?: OverridesSource;
}

export interface QuoteOptions {
  /**
   * Override source (or a fixed snapshot) for this call. Defaults to the
   * router's attached source; pass `null` to quote without overrides.
   */
  overrides?: OverridesSource | OverridesSnapshot | null;
  /** Inject the Bebop default slot when no Bebop entry is present (default true). */
  bebopDefault?: boolean;
  /**
   * Restrict the quote to these venues: a single entry quotes that venue
   * directly, several pick the best among them. Must be non-empty when
   * present; omit to quote across every whitelisted venue.
   */
  venues?: readonly Address[];
}

/** Per-swap options. */
export interface SwapOptions {
  /**
   * Restrict the swap to these venues: a single entry executes through that
   * venue directly (reverting `UnknownVenue` on a bad address), several
   * re-quote on-chain and fill via the best of them (unpriceable entries are
   * skipped). Must be non-empty when present; omit to swap through the
   * best-quoting venue overall.
   */
  venues?: readonly Address[];
  /**
   * Optional frontend fee skimmed from the output. When present the swap is
   * routed through the contract's `WithFee` selector; `bps` must be an
   * integer in [1, `MAX_FEE_BPS`] and the recipient non-zero (validated
   * before sending).
   */
  frontendFee?: FrontendFee;
  /**
   * Explicit gas limit for the transaction, in gas units. Overrides the
   * hardcoded per-function default (`GAS_LIMIT_BY_FUNCTION`); reflected by
   * `gasLimitFor`.
   */
  gasLimit?: bigint;
}

/** Decoded outcome of a mined swap (from the `Swapped` event). */
export interface SwapResult {
  hash: Hash;
  receipt: TransactionReceipt;
  amountIn: bigint;
  amountOut: bigint;
  /** The venue that filled, or the Uniswap fallback router address. */
  executedVenue: Address;
  recipient: Address;
  /** Present when the swap charged a frontend fee (`FrontendFeeCharged`). */
  fee?: FeeCharged;
}

/** Frontend fee a mined swap actually charged (from `FrontendFeeCharged`). */
export interface FeeCharged {
  recipient: Address;
  amount: bigint;
}

/**
 * Per-swap options for `swapSplit`. There is no `venues` option: a split
 * always plans over the whole whitelist.
 */
export interface SplitSwapOptions {
  /**
   * Optional frontend fee skimmed from the output. When present the swap is
   * routed through `swapSplitWithFeeV1`; validated like `SwapOptions.frontendFee`.
   */
  frontendFee?: FrontendFee;
  /**
   * Explicit gas limit for the transaction, in gas units. Overrides the
   * hardcoded per-function default (`GAS_LIMIT_BY_FUNCTION`); reflected by
   * `gasLimitForSplit`.
   */
  gasLimit?: bigint;
}

/** One leg of a split swap, from its router `Swapped` event. */
export interface SplitLeg {
  /** The venue that filled the leg, or the Uniswap fallback router for the remainder. */
  venue: Address;
  amountIn: bigint;
  /** The leg's GROSS output, before any frontend fee. */
  amountOut: bigint;
}

/** Decoded outcome of a mined split swap (from its `Swapped` events). */
export interface SplitSwapResult {
  hash: Hash;
  receipt: TransactionReceipt;
  /** Sum of the legs' inputs. */
  amountIn: bigint;
  /** NET output delivered to `recipient`: the legs' gross outputs minus the fee. */
  amountOut: bigint;
  /** Executed legs in execution order; the Uniswap remainder, if any, is last. */
  legs: SplitLeg[];
  recipient: Address;
  /** Present when the swap charged a frontend fee (`FrontendFeeCharged`). */
  fee?: FeeCharged;
}

export interface SplitQuoteOptions extends Pick<QuoteOptions, "overrides" | "bebopDefault"> {
  /**
   * Simulated sender; it must hold `amountIn` of `tokenIn` (or the ETH).
   * Defaults to the client's signer address.
   */
  account?: Address;
  /** Simulate `swapSplitWithFeeV1` with this fee, so `amountOut` is net of it. */
  frontendFee?: FrontendFee;
}

/** Result of a simulated split swap. */
export interface SplitQuote {
  /** Simulated output delivered to the account, NET of the fee when one is set. */
  amountOut: bigint;
  /** Simulated legs in execution order (gross outputs). */
  legs: SplitLeg[];
  /** Gas used by the simulated swap call. */
  gasUsed: bigint;
  /** Block number the simulation was pinned to, when overrides were applied. */
  blockNumber?: bigint;
}

/** Maximum frontend fee accepted by the router, in bps. */
export const MAX_FEE_BPS = 100;

/**
 * Mainnet address of the deployed `PropAMMRouter` proxy — the default target
 * the constructor binds to when no address is given. Pass an explicit address
 * (e.g. a testnet or local-fork deployment) to override it.
 */
export const MAINNET_ROUTER: Address = "0x4DdF368080CD7946db5b459aD591c350158175e1";

export class PropAmmRouter {
  readonly address: Address;
  readonly client: ContractClient;
  /** Source of pAMM state overrides quotes apply by default. */
  readonly overrides: OverridesSource;

  /**
   * @param address Router proxy to bind to; defaults to the mainnet deployment
   * (`MAINNET_ROUTER`).
   */
  constructor(
    client: ContractClient,
    address: Address = MAINNET_ROUTER,
    options: PropAmmRouterOptions = {},
  ) {
    this.client = client;
    this.address = address;
    this.overrides = options.overrides ?? new OverridesWsSource();
  }

  //--------//
  // Quotes //
  //--------//
  // The quote functions are nonpayable on-chain, so they go through
  // `ContractClient.call` (eth_call simulation) rather than `read`. By
  // default the simulation carries the latest pAMM state overrides (plus
  // their block number) so venues quote fresh off-chain liquidity.

  /**
   * Best quote across all whitelisted venues and the Uniswap V3 fallback, or
   * across `opts.venues` only. Restricted quotes fall back to the Uniswap V3
   * quote (reporting the fallback router as `venue`) when no listed venue can
   * be priced.
   */
  async quote(
    tokenIn: Address,
    tokenOut: Address,
    amountIn: bigint,
    opts?: QuoteOptions,
  ): Promise<Quote> {
    const { mode, venueArgs } = venueDispatch(opts?.venues);
    const [amountOut, venue] = await this.callRouter<[bigint, Address]>(
      QUOTE_SELECTORS[mode],
      [...venueArgs, tokenIn, tokenOut, amountIn],
      await this.resolveOverrides(opts),
    );
    return { amountOut, venue };
  }

  /**
   * Every venue that actually prices this pair, best output first.
   *
   * Each venue is quoted on its own through `quoteVenueV1`, which propagates
   * the venue's revert. Quoting them together would go through
   * `quoteSelectedVenuesV1`, which falls back to Uniswap and would report every
   * venue as alive. Venues that revert or quote zero are dropped, so the result
   * doubles as the venue list for `swapViaSelectedVenuesV1`.
   *
   * `opts.venues` narrows the candidates; by default every whitelisted venue is
   * tried. All of them price against one snapshot, so the outputs are
   * comparable — resolving overrides per venue would mix blocks.
   */
  async getQuotes(
    tokenIn: Address,
    tokenOut: Address,
    amountIn: bigint,
    opts?: QuoteOptions,
  ): Promise<Quote[]> {
    const venues = opts?.venues ?? (await this.getWhitelistedVenues());
    const snapshot = await this.resolveSnapshot(opts);
    const quotes = await Promise.all(
      venues.map(async (venue) => {
        try {
          return await this.quote(tokenIn, tokenOut, amountIn, {
            ...opts,
            overrides: snapshot ?? null,
            venues: [venue],
          });
        } catch (error) {
          // Only a revert means "this venue does not price the pair". Anything
          // else (transport, node) must surface instead of silently shortening
          // the list.
          if (isRevert(error)) return undefined;
          throw error;
        }
      }),
    );
    return quotes
      .filter((quote): quote is Quote => quote !== undefined && quote.amountOut > 0n)
      .sort((a, b) => (a.amountOut === b.amountOut ? 0 : a.amountOut > b.amountOut ? -1 : 1));
  }

  /**
   * Quote a split swap by simulating it with `eth_simulateV1`, as there is no
   * on-chain split quote. The simulation runs `approve(router, 0)`,
   * `approve(router, amountIn)` (skipped for ETH input) and then the split
   * swap from `opts.account`, with `amountOutMin = 0` and the account as
   * recipient, under the same state and block overrides `quote` applies.
   * With overrides the simulation builds on the parent of the snapshot's block
   * (the state Titan computed them against); without, on `latest`. Nonce and
   * gas-price checks are off, but the account must hold `amountIn` of
   * `tokenIn`.
   *
   * The quote is one simulation at one block: the router re-plans the split on
   * execution, so the executed legs can differ. Throws the router's named
   * revert when the simulated swap reverts, and a specific error when the RPC
   * does not implement `eth_simulateV1`.
   */
  async quoteSplit(
    tokenIn: Address,
    tokenOut: Address,
    amountIn: bigint,
    opts: SplitQuoteOptions = {},
  ): Promise<SplitQuote> {
    const account = opts.account ?? this.client.walletClient?.account?.address;
    if (!account) {
      throw new Error(
        "quoteSplit needs an account to simulate from: pass opts.account or use a client with a signer",
      );
    }
    const fee = opts.frontendFee;
    if (fee) validateFee(fee);

    const { stateOverride, blockNumber, blockTimestamp } = await this.resolveOverrides(opts);
    const deadline =
      blockTimestamp !== undefined
        ? blockTimestamp + BigInt(SPLIT_QUOTE_DEADLINE_SECS)
        : deadlineIn(SPLIT_QUOTE_DEADLINE_SECS);
    const native = isAddressEqual(tokenIn, ETH_SENTINEL);
    const functionName = fee ? SPLIT_SELECTORS.withFee : SPLIT_SELECTORS.plain;
    const swap = {
      account,
      to: this.address,
      abi: propAmmRouterAbi,
      functionName,
      args: [tokenIn, tokenOut, amountIn, 0n, account, deadline, ...(fee ? [fee] : [])],
      value: native ? amountIn : undefined,
    };
    const approve = (amount: bigint) => ({
      account,
      to: tokenIn,
      abi: erc20Abi,
      functionName: "approve",
      args: [this.address, amount],
    });
    // USDT reverts on a non-zero to non-zero approve, so reset the allowance first.
    const calls: readonly unknown[] = native ? [swap] : [approve(0n), approve(amountIn), swap];

    let blocks;
    try {
      blocks = await this.client.publicClient.simulateBlocks({
        blocks: [
          {
            blockOverrides: toBlockOverrides(blockNumber, blockTimestamp),
            stateOverrides: stateOverride,
            calls,
          },
        ],
        validation: false,
        // eth_simulateV1 rejects a simulated block number at or below its base
        // block, so `latest` fails once the node has imported Titan's block.
        ...(blockNumber !== undefined
          ? { blockNumber: blockNumber - 1n }
          : { blockTag: "latest" as const }),
      });
    } catch (error) {
      if (isUnsupportedMethod(error)) {
        throw new Error("this RPC does not support eth_simulateV1, which quoteSplit needs", {
          cause: error,
        });
      }
      throw error;
    }

    const results = blocks[0]?.calls;
    if (blocks.length !== 1 || results?.length !== calls.length) {
      throw new Error(
        `eth_simulateV1 returned ${results?.length ?? 0} call results in ${blocks.length} ` +
          `blocks, expected ${calls.length} in 1`,
      );
    }
    const result = results[results.length - 1];
    if (result.status !== "success") {
      throw result.error ?? new Error(`simulated ${functionName} failed without revert data`);
    }
    if (typeof result.result !== "bigint") {
      throw new Error(`simulated ${functionName} returned no amountOut`);
    }
    if (!result.logs) {
      throw new Error(`eth_simulateV1 returned no logs for the ${functionName} call`);
    }

    const amountOut = result.result;
    const split = decodeSplit(this.address, result.logs, `simulated ${functionName}`);
    const netOut = split.grossOut - (split.fee?.amount ?? 0n);
    if (netOut !== amountOut) {
      throw new Error(
        `simulated ${functionName} returned ${amountOut} but its Swapped/FrontendFeeCharged ` +
          `events add up to ${netOut}`,
      );
    }

    return {
      amountOut,
      legs: split.legs,
      gasUsed: result.gasUsed,
      ...(blockNumber !== undefined && { blockNumber }),
    };
  }

  //-------//
  // Swaps //
  //-------//
  // ETH input: when `tokenIn` is `ETH_SENTINEL` the router expects
  // `msg.value == amountIn`; the bindings attach it automatically. ERC-20
  // input requires a prior allowance for the router (see `approve`).

  /**
   * Swap through the best-quoting venue, or through `opts.venues` only (see
   * `SwapOptions.venues` for the single- vs multi-entry semantics).
   * `opts.frontendFee` routes the call through the contract's `WithFee`
   * selector, which skims the fee from the output.
   */
  async swap(params: SwapParams, opts: SwapOptions = {}): Promise<Hash> {
    const { mode, venueArgs } = venueDispatch(opts.venues);
    const fee = opts.frontendFee;
    if (fee) validateFee(fee);

    const selectors = SWAP_SELECTORS[mode];
    return this.client.write({
      address: this.address,
      abi: propAmmRouterAbi,
      // The `WithFee` selectors take the same tuple plus the fee struct last.
      functionName: fee ? selectors.withFee : selectors.plain,
      args: [
        ...venueArgs,
        params.tokenIn,
        params.tokenOut,
        params.amountIn,
        params.amountOutMin,
        params.recipient,
        params.deadline,
        ...(fee ? [fee] : []),
      ],
      // Native-ETH input is signalled by the sentinel and paid via msg.value.
      value: isAddressEqual(params.tokenIn, ETH_SENTINEL) ? params.amountIn : undefined,
      // Explicit override; falls back to the per-function default in `write`.
      gasLimit: opts.gasLimit,
    });
  }

  /** Same as `swap`, but waits for the receipt and decodes the result. */
  async swapAndWait(params: SwapParams, opts: SwapOptions = {}): Promise<SwapResult> {
    return this.decodeSwap(await this.swap(params, opts), false);
  }

  /**
   * The gas limit `swap`/`swapAndWait` will attach for these options — the
   * explicit `opts.gasLimit` if set, otherwise the hardcoded per-function
   * default from {@link GAS_LIMIT_BY_FUNCTION}. Use it to preview the maximum
   * network fee (gasLimit × gas price) without sending, or to size a balance
   * check. Pure: no RPC call.
   */
  gasLimitFor(opts: SwapOptions = {}): bigint {
    if (opts.gasLimit !== undefined) return opts.gasLimit;
    const { mode } = venueDispatch(opts.venues);
    const selectors = SWAP_SELECTORS[mode];
    return GAS_LIMIT_BY_FUNCTION[opts.frontendFee ? selectors.withFee : selectors.plain];
  }

  /**
   * Wait until a swap transaction is mined and decode its outcome from the
   * router's `Swapped` (and, when present, `FrontendFeeCharged`) events.
   * Throws if the transaction reverted or emitted no `Swapped` event, and for
   * a split swap (use `waitForSplitSwap`): one that calls the router's split
   * entrypoints directly, or any transaction with several router `Swapped`
   * events. A one-leg split sent through another contract cannot be told
   * apart from a regular swap, and with a fee its `amountOut` is then gross.
   * Fetches the transaction to check its calldata (one extra RPC call;
   * `swapAndWait` skips it).
   */
  async waitForSwap(hash: Hash): Promise<SwapResult> {
    return this.decodeSwap(hash, true);
  }

  private async decodeSwap(hash: Hash, checkSplitCall: boolean): Promise<SwapResult> {
    const receipt = await this.client.waitForTransaction(hash);
    if (receipt.status !== "success") {
      throw new Error(`swap transaction ${hash} reverted`);
    }

    if (checkSplitCall) {
      const tx = await this.client.publicClient.getTransaction({ hash });
      const selector = tx.input.slice(0, 10).toLowerCase() as Hex;
      if (tx.to && isAddressEqual(tx.to, this.address) && SPLIT_SWAP_SIGHASHES.includes(selector)) {
        throw new Error(
          `transaction ${hash} calls a split swap entrypoint (${selector}) on ${this.address}, decode it with waitForSplitSwap`,
        );
      }
    }

    const routerLogs = receipt.logs.filter((log) => isAddressEqual(log.address, this.address));

    const swaps = parseEventLogs({
      abi: propAmmRouterAbi,
      eventName: "Swapped",
      logs: routerLogs,
    });
    const [swapped] = swaps;
    if (!swapped) {
      throw new Error(`transaction ${hash} emitted no Swapped event from ${this.address}`);
    }
    if (swaps.length > 1) {
      throw new Error(
        `transaction ${hash} emitted ${swaps.length} Swapped events from ${this.address}: a split swap (decode it with waitForSplitSwap) or several swaps in one transaction`,
      );
    }

    const [feeCharged] = parseEventLogs({
      abi: propAmmRouterAbi,
      eventName: "FrontendFeeCharged",
      logs: routerLogs,
    });

    return {
      hash,
      receipt,
      amountIn: swapped.args.amountIn,
      amountOut: swapped.args.amountOut,
      executedVenue: swapped.args.marketMaker,
      recipient: swapped.args.recipient,
      ...(feeCharged && {
        fee: { recipient: feeCharged.args.feeRecipient, amount: feeCharged.args.feeAmount },
      }),
    };
  }

  //-------------//
  // Split swaps //
  //-------------//
  // The router plans the split on-chain over the whole whitelist: up to
  // `MAX_LEGS` propAMM legs, plus one coalesced Uniswap V3 leg for any
  // remainder and for the input of any leg that fails at execution.
  // `amountOutMin` (net of the fee) is the only protection against an
  // execution worse than the quote, so set it tight.

  /**
   * Split one exact-input swap across whitelisted venues (`swapSplitV1`, or
   * `swapSplitWithFeeV1` when `opts.frontendFee` is set). Same `SwapParams`
   * as `swap`; ETH input attaches `msg.value`, ERC-20 input needs an
   * allowance. Reverts `TooManyVenues` when `isSplitAvailable()` is false.
   */
  async swapSplit(params: SwapParams, opts: SplitSwapOptions = {}): Promise<Hash> {
    const fee = opts.frontendFee;
    if (fee) validateFee(fee);

    return this.client.write({
      address: this.address,
      abi: propAmmRouterAbi,
      functionName: fee ? SPLIT_SELECTORS.withFee : SPLIT_SELECTORS.plain,
      args: [
        params.tokenIn,
        params.tokenOut,
        params.amountIn,
        params.amountOutMin,
        params.recipient,
        params.deadline,
        ...(fee ? [fee] : []),
      ],
      value: isAddressEqual(params.tokenIn, ETH_SENTINEL) ? params.amountIn : undefined,
      gasLimit: opts.gasLimit,
    });
  }

  /** Same as `swapSplit`, but waits for the receipt and decodes every leg. */
  async swapSplitAndWait(
    params: SwapParams,
    opts: SplitSwapOptions = {},
  ): Promise<SplitSwapResult> {
    return this.waitForSplitSwap(await this.swapSplit(params, opts));
  }

  /**
   * The gas limit `swapSplit`/`swapSplitAndWait` will attach for these
   * options: the explicit `opts.gasLimit` if set, otherwise the hardcoded
   * per-function default from {@link GAS_LIMIT_BY_FUNCTION}. Pure: no RPC call.
   */
  gasLimitForSplit(opts: SplitSwapOptions = {}): bigint {
    if (opts.gasLimit !== undefined) return opts.gasLimit;
    return GAS_LIMIT_BY_FUNCTION[
      opts.frontendFee ? SPLIT_SELECTORS.withFee : SPLIT_SELECTORS.plain
    ];
  }

  /**
   * Wait until a split swap is mined and decode every leg from the router's
   * `Swapped` events, in execution order, plus `FrontendFeeCharged` when
   * present. Throws if the transaction reverted or emitted no `Swapped` event.
   */
  async waitForSplitSwap(hash: Hash): Promise<SplitSwapResult> {
    const receipt = await this.client.waitForTransaction(hash);
    if (receipt.status !== "success") {
      throw new Error(`split swap transaction ${hash} reverted`);
    }

    const { legs, grossOut, recipient, fee } = decodeSplit(
      this.address,
      receipt.logs,
      `transaction ${hash}`,
    );
    return {
      hash,
      receipt,
      amountIn: legs.reduce((sum, leg) => sum + leg.amountIn, 0n),
      amountOut: grossOut - (fee?.amount ?? 0n),
      legs,
      recipient,
      ...(fee && { fee }),
    };
  }

  //--------//
  // ERC-20 //
  //--------//

  /** Approve the router to pull `amount` of `token` from the signer. */
  async approve(token: Address, amount: bigint): Promise<Hash> {
    return this.client.write({
      address: token,
      abi: erc20Abi,
      functionName: "approve",
      args: [this.address, amount],
    });
  }

  /** Current router allowance of `token` granted by `owner`. */
  async allowance(token: Address, owner: Address): Promise<bigint> {
    return this.client.read<bigint>({
      address: token,
      abi: erc20Abi,
      functionName: "allowance",
      args: [owner, this.address],
    });
  }

  //-------//
  // Views //
  //-------//

  /** The Uniswap fallback "venue" address (dynamic router configuration). */
  async fallbackSwapRouter(): Promise<Address> {
    return this.readRouter<Address>("fallbackSwapRouter");
  }

  async fallbackQuoter(): Promise<Address> {
    return this.readRouter<Address>("fallbackQuoter");
  }

  async fallbackFee(): Promise<number> {
    return this.readRouter<number>("fallbackFee");
  }

  /** Raw per-pair fee override (0 if unset). Order-independent. */
  async getPairFee(tokenA: Address, tokenB: Address): Promise<number> {
    return this.readRouter<number>("getPairFee", [tokenA, tokenB]);
  }

  /** Effective Uniswap V3 fallback tier for a pair (override or global). */
  async resolvedFee(tokenIn: Address, tokenOut: Address): Promise<number> {
    return this.readRouter<number>("resolvedFee", [tokenIn, tokenOut]);
  }

  async isWhitelistedVenue(venue: Address): Promise<boolean> {
    return this.readRouter<boolean>("isWhitelistedVenue", [venue]);
  }

  /** Every whitelisted propAMM venue (excludes the Uniswap fallback). */
  async getWhitelistedVenues(): Promise<readonly Address[]> {
    return this.readRouter<readonly Address[]>("getWhitelistedVenues");
  }

  async paused(): Promise<boolean> {
    return this.readRouter<boolean>("paused");
  }

  /**
   * False once the whitelist exceeds `maxSplitVenues()`; split swaps then
   * revert `TooManyVenues`. Every other entrypoint is unaffected.
   */
  async isSplitAvailable(): Promise<boolean> {
    return this.readRouter<boolean>("isSplitAvailable");
  }

  /** Largest whitelist a split swap will plan over. */
  async maxSplitVenues(): Promise<bigint> {
    return this.readRouter<bigint>("maxSplitVenues");
  }

  //-----------//
  // Internals //
  //-----------//

  private async readRouter<T>(functionName: string, args: readonly unknown[] = []): Promise<T> {
    return this.client.read<T>({
      address: this.address,
      abi: propAmmRouterAbi,
      functionName,
      args,
    });
  }

  private async callRouter<T>(
    functionName: string,
    args: readonly unknown[],
    overrides: {
      stateOverride?: StateOverride;
      blockNumber?: bigint;
      blockTimestamp?: bigint;
    } = {},
  ): Promise<T> {
    return this.client.call<T>({
      address: this.address,
      abi: propAmmRouterAbi,
      functionName,
      args,
      ...overrides,
    });
  }

  /**
   * Resolve a quote's override options into eth_call parameters: pick the
   * per-call source/snapshot (or the router's attached source), then flatten
   * the snapshot into viem's state-override format. The snapshot's block
   * number and timestamp are attached only alongside overrides — venues
   * revert when the simulated block context doesn't match their pushed state.
   * The timestamp is the slot's canonical block time (`genesis + slot*12`),
   * falling back to the emit time when no slot is present; venues validate
   * `block.timestamp` against the state they pushed, which is keyed to the slot,
   * not to the frame's emit time.
   */
  /**
   * Resolve a quote's override options down to a single snapshot. Split out of
   * `resolveOverrides` so a multi-venue caller can pull one snapshot and price
   * every venue against it.
   */
  private async resolveSnapshot(
    opts?: Pick<QuoteOptions, "overrides">,
  ): Promise<OverridesSnapshot | undefined> {
    const chosen = opts?.overrides === undefined ? this.overrides : opts.overrides;
    if (chosen === null) return undefined;
    const snapshot = isOverridesSource(chosen) ? await chosen.getOverrides() : chosen;
    return snapshot ?? undefined;
  }

  private async resolveOverrides(
    opts?: Pick<QuoteOptions, "overrides" | "bebopDefault">,
  ): Promise<{ stateOverride?: StateOverride; blockNumber?: bigint; blockTimestamp?: bigint }> {
    const snapshot = await this.resolveSnapshot(opts);
    if (!snapshot) return {};

    const stateOverride = toStateOverride(snapshot, { bebopDefault: opts?.bebopDefault });
    if (stateOverride.length === 0) return {};

    return {
      stateOverride,
      blockNumber: snapshot.blockNumber,
      blockTimestamp: blockTimeSecs(snapshot),
    };
  }
}

/** True when the node rejected the RPC method itself as unknown or unsupported. */
function isUnsupportedMethod(error: unknown): boolean {
  return (
    error instanceof BaseError &&
    error.walk(
      (inner) =>
        inner instanceof MethodNotFoundRpcError || inner instanceof MethodNotSupportedRpcError,
    ) !== null
  );
}

/** Block overrides for a simulation: present only when the overrides pinned a block. */
function toBlockOverrides(
  blockNumber: bigint | undefined,
  blockTimestamp: bigint | undefined,
): { number?: bigint; time?: bigint } | undefined {
  if (blockNumber === undefined && blockTimestamp === undefined) return undefined;
  return {
    ...(blockNumber !== undefined && { number: blockNumber }),
    ...(blockTimestamp !== undefined && { time: blockTimestamp }),
  };
}

/**
 * Decode a split swap's legs (router `Swapped` logs, in log order) and its
 * `FrontendFeeCharged`, ignoring logs from any other address. Throws when no
 * leg is found or the legs disagree on who the swap was for, since either
 * means the logs are not one split swap.
 */
function decodeSplit(
  router: Address,
  logs: readonly Log[],
  context: string,
): { legs: SplitLeg[]; grossOut: bigint; recipient: Address; fee?: FeeCharged } {
  const routerLogs = logs.filter((log) => isAddressEqual(log.address, router));
  const swaps = parseEventLogs({ abi: propAmmRouterAbi, eventName: "Swapped", logs: routerLogs });
  const [first] = swaps;
  if (!first) {
    throw new Error(`${context} emitted no Swapped event from ${router}`);
  }
  for (const { args } of swaps) {
    if (
      !isAddressEqual(args.recipient, first.args.recipient) ||
      !isAddressEqual(args.sender, first.args.sender) ||
      !isAddressEqual(args.tokenIn, first.args.tokenIn) ||
      !isAddressEqual(args.tokenOut, first.args.tokenOut)
    ) {
      throw new Error(`${context} emitted Swapped events from ${router} for different swaps`);
    }
  }

  const fees = parseEventLogs({
    abi: propAmmRouterAbi,
    eventName: "FrontendFeeCharged",
    logs: routerLogs,
  });
  if (fees.length > 1) {
    throw new Error(`${context} emitted ${fees.length} FrontendFeeCharged events from ${router}`);
  }
  const [feeCharged] = fees;

  const legs = swaps.map(({ args }) => ({
    venue: args.marketMaker,
    amountIn: args.amountIn,
    amountOut: args.amountOut,
  }));
  return {
    legs,
    grossOut: legs.reduce((sum, leg) => sum + leg.amountOut, 0n),
    recipient: first.args.recipient,
    ...(feeCharged && {
      fee: { recipient: feeCharged.args.feeRecipient, amount: feeCharged.args.feeAmount },
    }),
  };
}

/** True when the error carries an on-chain revert, rather than a transport failure. */
function isRevert(error: unknown): boolean {
  return (
    error instanceof BaseError &&
    error.walk((inner) => inner instanceof ContractFunctionRevertedError) !== null
  );
}

/**
 * Canonical block time (seconds) for a snapshot: derived from the beacon slot
 * (`genesis + slot*12`), falling back to the emit timestamp when no slot is
 * present, or `undefined` when neither is known.
 */
function blockTimeSecs(snapshot: OverridesSnapshot): bigint | undefined {
  if (snapshot.slot !== undefined) return BEACON_GENESIS_TS + snapshot.slot * SECS_PER_SLOT;
  if (snapshot.timestampNs !== undefined) return snapshot.timestampNs / 1_000_000_000n;
  return undefined;
}

/** Quote selector per venue-restriction mode. */
const QUOTE_SELECTORS = {
  all: "quoteV1",
  single: "quoteVenueV1",
  selected: "quoteSelectedVenuesV1",
} as const;

/** Split swap selectors (plain / frontend-fee). */
const SPLIT_SELECTORS = { plain: "swapSplitV1", withFee: "swapSplitWithFeeV1" } as const;

/** 4-byte function selectors of the split swap entrypoints, lowercased. */
const SPLIT_SWAP_SIGHASHES: readonly Hex[] = Object.values(SPLIT_SELECTORS).map((name) =>
  toFunctionSelector(getAbiItem({ abi: propAmmRouterAbi, name }) as AbiFunction),
);

/** How far past the simulated block time `quoteSplit` sets the swap deadline, in seconds. */
const SPLIT_QUOTE_DEADLINE_SECS = 3600;

/** Swap selector pairs (plain / frontend-fee) per venue-restriction mode. */
const SWAP_SELECTORS = {
  all: { plain: "swapV1", withFee: "swapWithFeeV1" },
  single: { plain: "swapViaVenueV1", withFee: "swapViaVenueWithFeeV1" },
  selected: { plain: "swapViaSelectedVenuesV1", withFee: "swapViaSelectedVenuesWithFeeV1" },
} as const;

/**
 * Resolve a venue restriction into the selector mode and its leading args: a
 * single venue targets the direct `Venue` entrypoint, several the
 * `SelectedVenues` one. Empty restrictions throw — omit `venues` instead.
 */
function venueDispatch(venues: readonly Address[] | undefined): {
  mode: keyof typeof QUOTE_SELECTORS;
  venueArgs: readonly unknown[];
} {
  if (venues === undefined) return { mode: "all", venueArgs: [] };
  if (venues.length === 0) {
    throw new RangeError("venues must not be empty — omit it to use every whitelisted venue");
  }
  if (venues.length === 1) return { mode: "single", venueArgs: [venues[0]] };
  return { mode: "selected", venueArgs: [venues] };
}

function isOverridesSource(value: OverridesSource | OverridesSnapshot): value is OverridesSource {
  return typeof (value as OverridesSource).getOverrides === "function";
}

/** Throws unless the fee has an integer bps in [1, MAX_FEE_BPS] and a non-zero recipient. */
function validateFee(fee: FrontendFee): void {
  if (!Number.isInteger(fee.bps) || fee.bps < 1 || fee.bps > MAX_FEE_BPS) {
    throw new RangeError(`fee bps must be an integer in [1, ${MAX_FEE_BPS}], got ${fee.bps}`);
  }
  if (isAddressEqual(fee.recipient, zeroAddress)) {
    throw new RangeError("fee recipient must not be the zero address");
  }
}
