/**
 * Thin wrappers around viem for reading from and writing to contracts.
 *
 * Domain-specific bindings (router, ...) are built on top of
 * `ContractClient.read` / `call` / `write` with their own ABIs.
 */

import {
  createPublicClient,
  createWalletClient,
  decodeFunctionResult,
  encodeFunctionData,
  http,
  type Abi,
  type Account,
  type Address,
  type BaseError,
  type Chain,
  type Hash,
  type PublicClient,
  type StateOverride,
  type WalletClient,
} from "viem";
import { getContractError } from "viem/utils";

export interface ContractClientOptions {
  /** JSON-RPC endpoint, e.g. `http://localhost:8545`. */
  rpcUrl: string;
  /** Target chain (e.g. `mainnet` or `anvil` from `propamm/common/chains`). */
  chain: Chain;
  /** Account used to sign transactions. Omit for a read-only client. */
  account?: Account;
}

/**
 * Prebuilt viem clients for {@link ContractClient.fromClients} — the path for a
 * browser/injected wallet such as MetaMask (e.g. wagmi's `usePublicClient` /
 * `useWalletClient`). Such wallets sign over their own EIP-1193 transport,
 * which a client built from `rpcUrl` cannot reach: a wallet client created with
 * `http(rpcUrl)` sends `eth_sendTransaction` to the RPC node, which holds no
 * key for the user's account and rejects it. Passing the wallet's own client
 * routes the signing request to the wallet instead.
 */
export interface ProvidedClients {
  /** Public client for reads and `eth_call` simulations. */
  publicClient: PublicClient;
  /** Wallet client for writes; its bound account is the signer. Omit for a read-only client. */
  walletClient?: WalletClient;
}

export interface ReadParams {
  address: Address;
  abi: Abi;
  functionName: string;
  args?: readonly unknown[];
}

export interface WriteParams extends ReadParams {
  /** ETH value to send along with the call, in wei. */
  value?: bigint;
  /**
   * Explicit gas limit. Overrides both the per-function default
   * ({@link GAS_LIMIT_BY_FUNCTION}) and viem's estimation.
   */
  gasLimit?: bigint;
}

/**
 * Hardcoded gas limit per on-chain function. `write` attaches this value
 * directly to the transaction, skipping gas estimation entirely — estimation
 * under-shoots when execution takes a heavier branch than it simulated (e.g. a
 * cheap venue fill estimated, but the ~2x-costlier Uniswap fallback executed).
 *
 * Keyed by on-chain function name; the tiers reflect how much quoting each
 * entrypoint does (none → all venues). Functions absent here are sent without an
 * explicit gas limit, so viem estimates them as usual.
 *
 * Values are a worst-case bound plus 15% headroom, measured against the live
 * 12-venue whitelist with Titan's pAMM state: every venue's costliest quote (the
 * all-venue tiers), plus the costliest execution path (a venue under-fills, then
 * the Uniswap fallback runs), plus the fee skim, scaled for 63/64 gas forwarding.
 * Metric dominates (~1.1M gas per quote, ~1.3M per swap). Every venue added to
 * the whitelist adds its quote cost to the all-venue tiers.
 *
 * The split entries (`swapSplitV1`, `swapSplitWithFeeV1`) cannot be bounded
 * that way: split planning gas grows with the order size and the whitelist, so
 * no fixed limit covers every order. They are the most gas a split needed in
 * repeated USDC↔WETH runs against the live 14-venue whitelist with Titan's pAMM
 * state (~6.3M, a $1M order), scaled for 63/64 forwarding, plus 15% headroom.
 * Larger orders need more ($2.5M took 7.7M–23.2M, median 10.4M): pass an
 * explicit `gasLimit`. EIP-7825 caps a transaction at 16,777,216 gas, so a
 * split needing more cannot execute at all; size the order down or use `swap`.
 */
export const GAS_LIMIT_BY_FUNCTION: Record<string, bigint> = {
  swapV1: 4_500_000n,
  swapWithFeeV1: 4_700_000n,
  swapViaSelectedVenuesV1: 4_500_000n,
  swapViaSelectedVenuesWithFeeV1: 4_700_000n,
  swapViaVenueV1: 2_100_000n,
  swapViaVenueWithFeeV1: 2_200_000n,
  swapSplitV1: 7_400_000n,
  swapSplitWithFeeV1: 7_500_000n,
};

export interface CallParams extends WriteParams {
  /** State overrides applied to the `eth_call` (third RPC parameter). */
  stateOverride?: StateOverride;
  /** Pin the simulated `block.number` (block override, fourth RPC parameter). */
  blockNumber?: bigint;
  /** Pin the simulated `block.timestamp`, in seconds (block override). */
  blockTimestamp?: bigint;
}

export class ContractClient {
  readonly publicClient: PublicClient;
  readonly walletClient?: WalletClient;
  private readonly account?: Account;

  private constructor(publicClient: PublicClient, walletClient?: WalletClient, account?: Account) {
    this.publicClient = publicClient;
    this.walletClient = walletClient;
    this.account = account;
  }

  /**
   * Build a client from an RPC endpoint. With an `account` (a local/private-key
   * account) the wallet client signs locally and broadcasts via `rpcUrl`.
   */
  static fromRpc({ rpcUrl, chain, account }: ContractClientOptions): ContractClient {
    const transport = http(rpcUrl);
    const publicClient = createPublicClient({ chain, transport });
    const walletClient = account ? createWalletClient({ account, chain, transport }) : undefined;
    return new ContractClient(publicClient, walletClient, account);
  }

  /**
   * Build a client from prebuilt viem clients instead of an RPC endpoint — use
   * this to sign through a browser/injected wallet (see {@link ProvidedClients}).
   */
  static fromClients({ publicClient, walletClient }: ProvidedClients): ContractClient {
    return new ContractClient(publicClient, walletClient, walletClient?.account);
  }

  /** Call a read-only (view/pure) contract function. */
  async read<T = unknown>(params: ReadParams): Promise<T> {
    const result = await this.publicClient.readContract({
      address: params.address,
      abi: params.abi,
      functionName: params.functionName,
      args: params.args ?? [],
    });
    return result as T;
  }

  /**
   * Simulate a state-changing function via `eth_call` and return its result
   * without sending a transaction. Useful for nonpayable functions that are
   * effectively queries (e.g. on-chain quotes). Optionally applies state and
   * block-number overrides to the simulation.
   */
  async call<T = unknown>(params: CallParams): Promise<T> {
    // viem's simulateContract doesn't support overrides, so override-carrying
    // calls go through the raw `call` action with manual encode/decode.
    if (
      params.stateOverride ||
      params.blockNumber !== undefined ||
      params.blockTimestamp !== undefined
    ) {
      return this.callWithOverrides(params);
    }

    const { result } = await this.publicClient.simulateContract({
      account: this.account,
      address: params.address,
      abi: params.abi,
      functionName: params.functionName,
      args: params.args ?? [],
      value: params.value,
    });
    return result as T;
  }

  private async callWithOverrides<T>(params: CallParams): Promise<T> {
    const args = params.args ?? [];
    const calldata = encodeFunctionData({
      abi: params.abi,
      functionName: params.functionName,
      args,
    });

    const blockOverrides =
      params.blockNumber !== undefined || params.blockTimestamp !== undefined
        ? {
            ...(params.blockNumber !== undefined && { number: params.blockNumber }),
            ...(params.blockTimestamp !== undefined && { time: params.blockTimestamp }),
          }
        : undefined;

    let returnData;
    try {
      ({ data: returnData } = await this.publicClient.call({
        account: this.account,
        to: params.address,
        data: calldata,
        value: params.value,
        stateOverride: params.stateOverride,
        blockOverrides,
      }));
    } catch (error) {
      // Re-shape the raw call error so custom contract errors decode by name.
      throw getContractError(error as BaseError, {
        abi: params.abi,
        address: params.address,
        args,
        functionName: params.functionName,
      });
    }

    if (!returnData) {
      throw new Error(`call to ${params.functionName} at ${params.address} returned no data`);
    }
    return decodeFunctionResult({
      abi: params.abi,
      functionName: params.functionName,
      data: returnData,
    }) as T;
  }

  /**
   * Send a state-changing contract call. Simulates first so reverts surface
   * as errors before any gas is spent. Returns the transaction hash.
   *
   * Gas limit precedence: an explicit `params.gas`, else the per-function
   * default ({@link GAS_LIMIT_BY_FUNCTION}), else viem's estimation.
   */
  async write(params: WriteParams): Promise<Hash> {
    if (!this.walletClient || !this.account) {
      throw new Error("ContractClient was created without an account; writes are unavailable");
    }

    const { request } = await this.publicClient.simulateContract({
      account: this.account,
      address: params.address,
      abi: params.abi,
      functionName: params.functionName,
      args: params.args ?? [],
      value: params.value,
    });

    return this.walletClient.writeContract({
      ...request,
      gas: params.gasLimit ?? GAS_LIMIT_BY_FUNCTION[params.functionName] ?? request.gas,
    });
  }

  /** Wait until a transaction is mined and return its receipt. */
  async waitForTransaction(hash: Hash) {
    return this.publicClient.waitForTransactionReceipt({ hash });
  }
}
