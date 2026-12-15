// Imports dist/: run through `pnpm test`, which builds first, or the results are stale.
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { describe, test } from "node:test";
import {
  createPublicClient,
  createWalletClient,
  custom,
  decodeEventLog,
  decodeFunctionData,
  encodeAbiParameters,
  encodeErrorResult,
  encodeEventTopics,
  erc20Abi,
  getAddress,
  hexToBigInt,
  numberToHex,
  parseAbi,
} from "viem";
import { mainnet } from "viem/chains";
import { ContractClient, GAS_LIMIT_BY_FUNCTION } from "../dist/client.js";
import { PropAmmRouter } from "../dist/router/index.js";
import { propAmmRouterAbi } from "../dist/router/abi.js";
import { BEACON_GENESIS_TS, SECS_PER_SLOT } from "../dist/overrides/index.js";
import { ETH_SENTINEL, USDC, USDT, WETH } from "../dist/common/tokens.js";

const fx = JSON.parse(readFileSync(new URL("./fixtures/split_simulate.json", import.meta.url)));
const ROUTER = fx.plain.router;
const SENDER = fx.plain.sender;
const OTHER = "0x00000000000000000000000000000000000beef0";
const DEAD = "0x000000000000000000000000000000000000dEaD";
const SNAP_BLOCK = 26637540n;
const SLOT = 13000000n;
const SNAP_TIME = BEACON_GENESIS_TS + SLOT * SECS_PER_SLOT;
const SNAPSHOT = {
  blockNumber: SNAP_BLOCK,
  slot: SLOT,
  perPamm: {
    "0x1111111111111111111111111111111111111111": {
      "0x2222222222222222222222222222222222222222": { "0x01": "0x02" },
    },
  },
};
const FEE_10 = { bps: 10, recipient: DEAD };
const APPROVED = fx.approve_ok;
const word = (n) => "0x" + n.toString(16).padStart(64, "0");

const isRouter = (log) => log.address.toLowerCase() === ROUTER;
const eventOf = (log) =>
  isRouter(log)
    ? decodeEventLog({ abi: propAmmRouterAbi, data: log.data, topics: log.topics })
    : null;
const isSwapped = (log) => eventOf(log)?.eventName === "Swapped";
const isFee = (log) => eventOf(log)?.eventName === "FrontendFeeCharged";
const routerEvents = (logs) => logs.map(eventOf).filter(Boolean);

function expected(logs) {
  const legs = [];
  let fee;
  for (const { eventName, args } of routerEvents(logs)) {
    if (eventName === "Swapped") {
      legs.push({ venue: args.marketMaker, amountIn: args.amountIn, amountOut: args.amountOut });
    } else {
      fee = { recipient: args.feeRecipient, amount: args.feeAmount };
    }
  }
  return { legs, fee, gross: legs.reduce((sum, leg) => sum + leg.amountOut, 0n) };
}

function rewriteSwapped(logs, change) {
  return logs.map((log) => {
    if (!isSwapped(log)) return log;
    const a = change({ ...eventOf(log).args });
    return {
      ...log,
      topics: encodeEventTopics({
        abi: propAmmRouterAbi,
        eventName: "Swapped",
        args: { sender: a.sender, tokenIn: a.tokenIn, tokenOut: a.tokenOut },
      }),
      data: encodeAbiParameters(
        parseAbi(["function f(uint256,uint256,address,address)"])[0].inputs,
        [a.amountIn, a.amountOut, a.recipient, a.marketMaker],
      ),
    };
  });
}

function rewriteFee(logs, change) {
  return logs.map((log) => {
    if (!isFee(log)) return log;
    const a = change({ ...eventOf(log).args });
    return {
      ...log,
      topics: encodeEventTopics({
        abi: propAmmRouterAbi,
        eventName: "FrontendFeeCharged",
        args: { feeRecipient: a.feeRecipient, tokenOut: a.tokenOut, payer: a.payer },
      }),
      data: word(a.feeAmount),
    };
  });
}

const feeFirst = (logs) => {
  const fee = logs.find(isFee);
  const rest = logs.filter((log) => log !== fee);
  const i = rest.findIndex(isSwapped);
  return [...rest.slice(0, i), fee, ...rest.slice(i)];
};
const withoutFirstLeg = (logs) => logs.filter((_, i) => i !== logs.findIndex(isSwapped));
const mangleFirst = (logs, pick, mangle) => {
  const i = logs.findIndex(pick);
  return logs.map((log, j) => (j === i ? mangle(log) : log));
};
const trailingWord = (log) => ({ ...log, data: log.data + "00".repeat(32) });
const missingWord = (log) => ({ ...log, data: log.data.slice(0, -64) });
const extraTopic = (log) => ({ ...log, topics: [...log.topics, word(1n)] });
const missingTopic = (log) => ({ ...log, topics: log.topics.slice(0, -1) });

function recording(handler) {
  const requests = [];
  const transport = custom({
    async request({ method, params }) {
      requests.push({ method, params });
      return handler(method, params);
    },
  });
  return { transport, requests, methods: () => requests.map((r) => r.method) };
}

function simulating(calls, block = {}) {
  return recording((method, params) => {
    assert.equal(method, "eth_simulateV1");
    const requested = params[0].blockStateCalls[0].blockOverrides ?? {};
    return [
      {
        number: requested.number ?? "0x1",
        timestamp: requested.time ?? "0x1",
        hash: "0x" + "ab".repeat(32),
        gasLimit: "0x1",
        gasUsed: "0x1",
        ...block,
        calls,
      },
    ];
  });
}

function routerOver(transport) {
  return new PropAmmRouter(
    ContractClient.fromClients({ publicClient: createPublicClient({ chain: mainnet, transport }) }),
    ROUTER,
  );
}

const callOf = (f, patch = {}) => ({ ...f.call, ...patch });
function quote(
  f,
  { swap = callOf(f), approvals = [APPROVED, APPROVED], block, req = {}, opts = {} } = {},
) {
  const rpc = simulating([...approvals, swap], block);
  const promise = routerOver(rpc.transport).quoteSplit(
    req.tokenIn ?? f.token_in,
    req.tokenOut ?? f.token_out,
    req.amountIn ?? BigInt(f.amount_in),
    { account: f.sender, overrides: SNAPSHOT, ...opts },
  );
  return { promise, rpc };
}

const REPLACED_HASH = "0x" + "77".repeat(32);
function receiptRouter(logs, { transactionHash = "0x" + "cd".repeat(32) } = {}) {
  const receipt = {
    status: "0x1",
    transactionHash,
    blockNumber: "0x10",
    blockHash: "0x" + "ef".repeat(32),
    logs: logs.map((log, i) => ({ ...log, logIndex: numberToHex(i), removed: false })),
    cumulativeGasUsed: "0x1",
    gasUsed: "0x1",
    effectiveGasPrice: "0x1",
    from: SENDER,
    to: OTHER,
    transactionIndex: "0x0",
    type: "0x2",
    logsBloom: "0x" + "00".repeat(256),
    contractAddress: null,
  };
  const rpc = recording((method) => {
    if (method === "eth_getTransactionReceipt") return receipt;
    if (method === "eth_blockNumber") return "0x20";
    if (method === "eth_chainId") return "0x1";
    throw new Error(`unexpected ${method}`);
  });
  return { router: routerOver(rpc.transport), rpc, hash: "0x" + "cd".repeat(32) };
}

describe("quoteSplit: payload and decoding", () => {
  for (const name of ["plain", "with_fee"]) {
    test(`${name}: base block is the snapshot's parent, three calls, fixture decoded`, async () => {
      const f = fx[name];
      const { promise, rpc } = quote(f, {
        opts: name === "with_fee" ? { frontendFee: FEE_10 } : {},
      });
      const result = await promise;

      const [payload, tag] = rpc.requests[0].params;
      assert.equal(tag, numberToHex(SNAP_BLOCK - 1n));
      assert.equal(payload.validation, false);
      const block = payload.blockStateCalls[0];
      assert.equal(BigInt(block.blockOverrides.number), SNAP_BLOCK);
      assert.equal(BigInt(block.blockOverrides.time), SNAP_TIME);
      assert.ok(Object.keys(block.stateOverrides).length > 0);
      assert.equal(block.calls.length, 3);
      for (const call of block.calls) assert.equal(call.from.toLowerCase(), SENDER);
      const approvals = block.calls
        .slice(0, 2)
        .map((c) => decodeFunctionData({ abi: erc20Abi, data: c.data }));
      assert.deepEqual(
        approvals.map((a) => [a.functionName, a.args[0].toLowerCase(), a.args[1]]),
        [
          ["approve", ROUTER, 0n],
          ["approve", ROUTER, BigInt(f.amount_in)],
        ],
      );
      const swap = decodeFunctionData({ abi: propAmmRouterAbi, data: block.calls[2].data });
      assert.equal(swap.functionName, name === "with_fee" ? "swapSplitWithFeeV1" : "swapSplitV1");
      assert.equal(swap.args[3], 0n);
      assert.equal(swap.args[4].toLowerCase(), SENDER);
      assert.equal(swap.args[5], SNAP_TIME + 3600n);
      const sent = block.calls[2].data;
      const deadline = 10 + 5 * 64;
      assert.equal(sent.slice(0, deadline), f.calldata.slice(0, deadline));
      assert.equal(sent.slice(deadline + 64), f.calldata.slice(deadline + 64));

      const exp = expected(f.call.logs);
      assert.equal(exp.legs.length, 2);
      assert.deepEqual(result.legs, exp.legs);
      assert.equal(result.amountOut, hexToBigInt(f.call.returnData));
      assert.equal(result.amountOut, exp.gross - (exp.fee?.amount ?? 0n));
      assert.equal(
        result.legs.reduce((sum, leg) => sum + leg.amountIn, 0n),
        BigInt(f.amount_in),
      );
      assert.equal(result.gasUsed, hexToBigInt(f.call.gasUsed));
      assert.equal(result.blockNumber, SNAP_BLOCK);
    });
  }

  test("ETH input without overrides: latest, one call carrying the value", async () => {
    const f = fx.eth_in;
    const rpc = simulating([f.call]);
    const result = await routerOver(rpc.transport).quoteSplit(
      ETH_SENTINEL,
      USDC,
      BigInt(f.amount_in),
      {
        account: f.sender,
        overrides: null,
      },
    );
    const [payload, tag] = rpc.requests[0].params;
    assert.equal(tag, "latest");
    const block = payload.blockStateCalls[0];
    assert.equal(block.blockOverrides, undefined);
    assert.equal(block.stateOverrides, undefined);
    assert.equal(block.calls.length, 1);
    assert.equal(BigInt(block.calls[0].value), BigInt(f.amount_in));
    assert.deepEqual(result.legs, expected(f.call.logs).legs);
    assert.equal(result.amountOut, hexToBigInt(f.call.returnData));
    assert.equal(result.blockNumber, undefined);
  });

  test("a reverted swap surfaces the router's named error", async () => {
    const { promise } = quote(fx.plain, { swap: fx.reverted_swap });
    await assert.rejects(promise, (error) => {
      const revert = error.walk((e) => e.name === "ContractFunctionRevertedError");
      assert.equal(revert?.data?.errorName, "IdenticalTokens");
      return true;
    });
  });

  test("a wrong number of call results is rejected", async () => {
    const { promise } = quote(fx.plain, { approvals: [APPROVED] });
    await assert.rejects(promise, /returned 2 call results in 1 blocks, expected 3 in 1/);
  });
});

describe("quoteSplit: the simulated trade must be the requested one (A7)", () => {
  const f = fx.plain;
  test("tokenIn", () =>
    assert.rejects(quote(f, { req: { tokenIn: USDT } }).promise, /not the requested/));
  test("tokenOut", () =>
    assert.rejects(quote(f, { req: { tokenOut: USDT } }).promise, /not the requested/));
  test("sender on every leg", () =>
    assert.rejects(
      quote(f, {
        swap: callOf(f, { logs: rewriteSwapped(f.call.logs, (a) => ({ ...a, sender: OTHER })) }),
      }).promise,
      /not the requested/,
    ));
  test("recipient on every leg", () =>
    assert.rejects(
      quote(f, {
        swap: callOf(f, { logs: rewriteSwapped(f.call.logs, (a) => ({ ...a, recipient: OTHER })) }),
      }).promise,
      /not the requested/,
    ));
  test("leg inputs sum to amountIn", () =>
    assert.rejects(
      quote(f, { req: { amountIn: BigInt(f.amount_in) + 1n } }).promise,
      /legs sold 50000000000 instead of 50000000001/,
    ));
  test("legs that disagree with each other", () => {
    let leg = 0;
    const logs = rewriteSwapped(f.call.logs, (a) => (leg++ === 0 ? { ...a, recipient: OTHER } : a));
    return assert.rejects(quote(f, { swap: callOf(f, { logs }) }).promise, /for different swaps/);
  });
  test("simulated block number", () =>
    assert.rejects(
      quote(f, { block: { number: numberToHex(SNAP_BLOCK + 1n) } }).promise,
      /simulated block 26637541 instead of the requested 26637540/,
    ));
  test("missing simulated block number", () =>
    assert.rejects(
      quote(f, { block: { number: null } }).promise,
      /simulated block null instead of the requested/,
    ));
  test("simulated timestamp (B3)", () =>
    assert.rejects(
      quote(f, { block: { timestamp: numberToHex(SNAP_TIME + 12n) } }).promise,
      new RegExp(`simulated timestamp ${SNAP_TIME + 12n} instead of the requested ${SNAP_TIME}`),
    ));
});

describe("quoteSplit: fee event (A7, B1)", () => {
  const ff = fx.with_fee;
  const feeQuote = (logs, opts = { frontendFee: FEE_10 }, extra = {}) =>
    quote(ff, { swap: callOf(ff, { logs, ...extra }), opts }).promise;

  test("fee requested, none charged", () =>
    assert.rejects(
      quote(fx.plain, { opts: { frontendFee: FEE_10 } }).promise,
      /charged no fee although \d+ was due/,
    ));
  test("fee charged, none requested", () =>
    assert.rejects(feeQuote(ff.call.logs, {}), /no fee was requested/));
  test("fee recipient", () =>
    assert.rejects(
      feeQuote(ff.call.logs, { frontendFee: { bps: 10, recipient: OTHER } }),
      /not the requested/,
    ));
  test("fee token (B1)", () =>
    assert.rejects(
      feeQuote(rewriteFee(ff.call.logs, (a) => ({ ...a, tokenOut: USDC }))),
      /not the requested/,
    ));
  test("fee payer (B1)", () =>
    assert.rejects(
      feeQuote(rewriteFee(ff.call.logs, (a) => ({ ...a, payer: OTHER }))),
      /not the requested/,
    ));
  test("fee amount (B1)", () => {
    const logs = rewriteFee(ff.call.logs, (a) => ({ ...a, feeAmount: a.feeAmount - 1n }));
    return assert.rejects(feeQuote(logs), /not the requested/);
  });
  test("a fee that floors to zero emits no event and is accepted", async () => {
    const logs = rewriteSwapped(fx.plain.call.logs, (a) => ({ ...a, amountOut: 3n }));
    const result = await quote(fx.plain, {
      swap: callOf(fx.plain, { logs, returnData: word(6n) }),
      opts: { frontendFee: { bps: 100, recipient: DEAD } },
    }).promise;
    assert.equal(result.amountOut, 6n);
  });
  test("a fee event when the requested fee floors to zero", () => {
    const tiny = rewriteFee(
      rewriteSwapped(ff.call.logs, (a) => ({ ...a, amountOut: 3n })),
      (a) => ({ ...a, feeAmount: 0n }),
    );
    return assert.rejects(feeQuote(tiny, undefined, { returnData: word(6n) }), /floors to zero/);
  });
});

describe("quoteSplit: return value against the events (A4, B2)", () => {
  const plain = fx.plain;
  const ff = fx.with_fee;
  const exp = expected(ff.call.logs);
  const net = exp.gross - exp.fee.amount;

  test("plain: return above the legs is rejected", () =>
    assert.rejects(
      quote(plain, {
        swap: callOf(plain, { returnData: word(expected(plain.call.logs).gross + 1n) }),
      }).promise,
      /returned \d+, but its Swapped\/FrontendFeeCharged events add up to/,
    ));
  test("a return value with a trailing word is rejected", () =>
    assert.rejects(
      quote(plain, {
        swap: callOf(plain, { returnData: plain.call.returnData + "00".repeat(32) }),
      }).promise,
      /not one uint256/,
    ));
  test("plain: return below the legs is rejected", () =>
    assert.rejects(
      quote(plain, {
        swap: callOf(plain, { returnData: word(expected(plain.call.logs).gross - 1n) }),
      }).promise,
      /returned \d+, but its Swapped\/FrontendFeeCharged events add up to/,
    ));
  test("fee, ERC-20 output: return above legs - fee is rejected", () =>
    assert.rejects(
      quote(ff, { swap: callOf(ff, { returnData: word(net + 1n) }), opts: { frontendFee: FEE_10 } })
        .promise,
      /events add up to/,
    ));
  test("fee, ERC-20 output: return below legs - fee is accepted as amountOut", async () => {
    const result = await quote(ff, {
      swap: callOf(ff, { returnData: word(net - 1n) }),
      opts: { frontendFee: FEE_10 },
    }).promise;
    assert.equal(result.amountOut, net - 1n);
  });

  const toEth = (logs) =>
    rewriteFee(
      rewriteSwapped(logs, (a) => ({ ...a, tokenOut: ETH_SENTINEL })),
      (a) => ({ ...a, tokenOut: ETH_SENTINEL }),
    );
  const ethQuote = (returnData) =>
    quote(ff, {
      swap: callOf(ff, { logs: toEth(ff.call.logs), returnData }),
      req: { tokenOut: ETH_SENTINEL },
      opts: { frontendFee: FEE_10 },
    }).promise;
  test("fee, ETH output: return equal to legs - fee is accepted", async () => {
    assert.equal((await ethQuote(word(net))).amountOut, net);
  });
  test("fee, ETH output: return below legs - fee is rejected", () =>
    assert.rejects(ethQuote(word(net - 1n)), /events add up to/));
});

describe("quoteSplit: approvals (A8)", () => {
  const f = fx.plain;
  const reason = encodeErrorResult({
    abi: parseAbi(["error Error(string message)"]),
    errorName: "Error",
    args: ["approve blocked"],
  });
  const failed = {
    status: "0x0",
    returnData: reason,
    gasUsed: "0x100",
    logs: [],
    error: { code: 3, message: "execution reverted", data: reason },
  };

  test("failing approve(0) names the step", () =>
    assert.rejects(
      quote(f, { approvals: [failed, APPROVED] }).promise,
      /simulated approve\(router, 0\) on 0x[0-9a-fA-F]{40} failed: [^]*approve blocked/,
    ));
  test("failing approve(amountIn) names the step", () =>
    assert.rejects(
      quote(f, { approvals: [APPROVED, failed] }).promise,
      /simulated approve\(router, 50000000000\) on .* failed/,
    ));
  test("approve returning false", () =>
    assert.rejects(
      quote(f, { approvals: [APPROVED, { ...APPROVED, returnData: word(0n) }] }).promise,
      /approve\(router, 50000000000\) on .* returned 0x0{64} instead of true/,
    ));
  test("approve returning a non-word", () =>
    assert.rejects(
      quote(f, { approvals: [{ ...APPROVED, returnData: "0x01" }, APPROVED] }).promise,
      /approve\(router, 0\) on .* returned 0x01 instead of true/,
    ));
  test("approve returning an odd-length word", () =>
    assert.rejects(
      quote(f, {
        approvals: [{ ...APPROVED, returnData: "0x" + "0".repeat(62) + "1" }, APPROVED],
      }).promise,
      /approve\(router, 0\) on .* returned 0x0+1 instead of true/,
    ));
  test("approve returning nothing (USDT) is accepted", async () => {
    const empty = { ...APPROVED, returnData: "0x" };
    const result = await quote(f, { approvals: [empty, empty] }).promise;
    assert.equal(result.legs.length, 2);
  });
});

describe("event order and count (A5, A6)", () => {
  const fee = fx.with_fee.call.logs;
  const plain = fx.plain.call.logs;
  const oneLegFeeSplit = withoutFirstLeg(fee);
  const regularFeeSwap = feeFirst(oneLegFeeSplit);

  test("waitForSplitSwap decodes both fixtures", async () => {
    for (const f of [fx.plain, fx.with_fee]) {
      const { router, hash } = receiptRouter(f.call.logs);
      const result = await router.waitForSplitSwap(hash);
      const exp = expected(f.call.logs);
      assert.deepEqual(result.legs, exp.legs);
      assert.equal(result.amountOut, hexToBigInt(f.call.returnData));
      assert.equal(result.amountIn, BigInt(f.amount_in));
      assert.equal(result.recipient.toLowerCase(), SENDER);
      assert.deepEqual(result.fee, exp.fee);
    }
  });
  test("waitForSplitSwap rejects a fee above the legs' output", async () => {
    const logs = rewriteFee(fee, (a) => ({ ...a, feeAmount: 2n ** 255n }));
    const { router, hash } = receiptRouter(logs);
    await assert.rejects(router.waitForSplitSwap(hash), /charged a fee of \d+ on \d+/);
  });
  test("waitForSwap rejects two Swapped", async () => {
    const { router, hash } = receiptRouter(plain);
    await assert.rejects(router.waitForSwap(hash), /emitted 2 Swapped events/);
  });
  test("waitForSwap rejects a one-leg fee split [Swapped, Fee] sent through another contract", async () => {
    const { router, hash } = receiptRouter(oneLegFeeSplit);
    await assert.rejects(
      router.waitForSwap(hash),
      /FrontendFeeCharged after Swapped .* waitForSplitSwap/,
    );
  });
  test("waitForSwap decodes a regular fee swap [Fee, Swapped] with its fee", async () => {
    const { router, hash } = receiptRouter(regularFeeSwap);
    const result = await router.waitForSwap(hash);
    const exp = expected(regularFeeSwap);
    assert.equal(result.amountOut, exp.legs[0].amountOut);
    assert.deepEqual(result.fee, exp.fee);
  });
  test("waitForSwap decodes a one-leg split without a fee", async () => {
    const logs = withoutFirstLeg(plain);
    const { router, hash } = receiptRouter(logs);
    const result = await router.waitForSwap(hash);
    assert.equal(result.amountOut, expected(logs).legs[0].amountOut);
    assert.equal(result.fee, undefined);
  });
  test("waitForSwap rejects two fees", async () => {
    const { router, hash } = receiptRouter([...regularFeeSwap, ...regularFeeSwap.filter(isFee)]);
    await assert.rejects(router.waitForSwap(hash), /emitted 2 FrontendFeeCharged events/);
  });
  test("split decoding rejects a fee before a leg", async () => {
    const { router, hash } = receiptRouter(regularFeeSwap);
    await assert.rejects(
      router.waitForSplitSwap(hash),
      /FrontendFeeCharged before a Swapped event/,
    );
    await assert.rejects(
      quote(fx.with_fee, {
        swap: callOf(fx.with_fee, { logs: feeFirst(fee) }),
        opts: { frontendFee: FEE_10 },
      }).promise,
      /FrontendFeeCharged before a Swapped event/,
    );
  });
  test("split decoding rejects the fee fixture repeated twice", async () => {
    const { router, hash } = receiptRouter([...fee, ...fee]);
    await assert.rejects(
      router.waitForSplitSwap(hash),
      /FrontendFeeCharged before a Swapped event/,
    );
  });
  test("split decoding rejects two fees after the legs", async () => {
    const { router, hash } = receiptRouter([...fee, ...fee.filter(isFee)]);
    await assert.rejects(router.waitForSplitSwap(hash), /emitted 2 FrontendFeeCharged events/);
  });
  test("plain fixture repeated twice: one 4-leg split on a receipt, rejected by quoteSplit", async () => {
    const { router, hash } = receiptRouter([...plain, ...plain]);
    assert.equal((await router.waitForSplitSwap(hash)).legs.length, 4);
    await assert.rejects(
      quote(fx.plain, { swap: callOf(fx.plain, { logs: [...plain, ...plain] }) }).promise,
      /legs sold 100000000000 instead of 50000000000/,
    );
  });
  test("a Swapped log from another address is ignored", async () => {
    const foreign = { ...plain.find(isSwapped), address: OTHER };
    const { router, hash } = receiptRouter([foreign, ...regularFeeSwap]);
    assert.equal(
      (await router.waitForSwap(hash)).amountOut,
      expected(regularFeeSwap).legs[0].amountOut,
    );
  });
});

describe("strict event decoding (A9, B4)", () => {
  const fee = fx.with_fee.call.logs;
  const regularFeeSwap = feeFirst(withoutFirstLeg(fee));
  const swapped = (got) => new RegExp(`router Swapped log has ${got}, expected 4 and 128$`);
  const feeCharged = (got) =>
    new RegExp(`router FrontendFeeCharged log has ${got}, expected 4 and 32$`);
  const cases = [
    [
      "Swapped with a trailing word",
      isSwapped,
      trailingWord,
      swapped("4 topics and 160 data bytes"),
    ],
    ["Swapped missing a word", isSwapped, missingWord, swapped("4 topics and 96 data bytes")],
    ["Swapped with an extra topic", isSwapped, extraTopic, swapped("5 topics and 128 data bytes")],
    ["Swapped missing a topic", isSwapped, missingTopic, swapped("3 topics and 128 data bytes")],
    [
      "FrontendFeeCharged with a trailing word",
      isFee,
      trailingWord,
      feeCharged("4 topics and 64 data bytes"),
    ],
    [
      "FrontendFeeCharged missing its data",
      isFee,
      missingWord,
      feeCharged("4 topics and 0 data bytes"),
    ],
    [
      "FrontendFeeCharged with an extra topic",
      isFee,
      extraTopic,
      feeCharged("5 topics and 32 data bytes"),
    ],
    [
      "FrontendFeeCharged missing a topic",
      isFee,
      missingTopic,
      feeCharged("3 topics and 32 data bytes"),
    ],
    [
      "FrontendFeeCharged with odd-length data",
      isFee,
      (log) => ({ ...log, data: log.data.slice(0, -1) }),
      feeCharged("4 topics and 31.5 data bytes"),
    ],
  ];
  for (const [label, pick, mangle, rejection] of cases) {
    test(`${label} is rejected by quoteSplit, waitForSplitSwap and waitForSwap`, async () => {
      await assert.rejects(
        quote(fx.with_fee, {
          swap: callOf(fx.with_fee, { logs: mangleFirst(fee, pick, mangle) }),
          opts: { frontendFee: FEE_10 },
        }).promise,
        rejection,
      );
      const split = receiptRouter(mangleFirst(fee, pick, mangle));
      await assert.rejects(split.router.waitForSplitSwap(split.hash), rejection);
      const single = receiptRouter(mangleFirst(regularFeeSwap, pick, mangle));
      await assert.rejects(single.router.waitForSwap(single.hash), rejection);
    });
  }
});

describe("receipt waiters", () => {
  test("waitForSwap and waitForSplitSwap never fetch the transaction", async () => {
    const regular = receiptRouter(feeFirst(withoutFirstLeg(fx.with_fee.call.logs)));
    await regular.router.waitForSwap(regular.hash);
    const split = receiptRouter(fx.with_fee.call.logs);
    await split.router.waitForSplitSwap(split.hash);
    for (const rpc of [regular.rpc, split.rpc]) {
      assert.deepEqual([...new Set(rpc.methods())], ["eth_getTransactionReceipt"]);
    }
  });

  test("the result hash is the mined receipt's (B6)", async () => {
    const regular = receiptRouter(feeFirst(withoutFirstLeg(fx.with_fee.call.logs)), {
      transactionHash: REPLACED_HASH,
    });
    assert.equal((await regular.router.waitForSwap(regular.hash)).hash, REPLACED_HASH);
    const split = receiptRouter(fx.with_fee.call.logs, { transactionHash: REPLACED_HASH });
    assert.equal((await split.router.waitForSplitSwap(split.hash)).hash, REPLACED_HASH);
  });

  test("swapAndWait sends, then reads only the receipt", async () => {
    const logs = feeFirst(withoutFirstLeg(fx.with_fee.call.logs));
    const sentHash = "0x" + "11".repeat(32);
    const rpc = recording((method) => {
      if (method === "eth_chainId") return "0x1";
      if (method === "eth_call")
        return encodeAbiParameters(parseAbi(["function f(uint256,address)"])[0].inputs, [
          1n,
          OTHER,
        ]);
      if (method === "eth_sendTransaction") return sentHash;
      if (method === "eth_getTransactionReceipt") {
        return {
          status: "0x1",
          transactionHash: sentHash,
          blockNumber: "0x10",
          blockHash: "0x" + "ef".repeat(32),
          logs: logs.map((log, i) => ({ ...log, logIndex: numberToHex(i), removed: false })),
          cumulativeGasUsed: "0x1",
          gasUsed: "0x1",
          effectiveGasPrice: "0x1",
          from: SENDER,
          to: ROUTER,
          transactionIndex: "0x0",
          type: "0x2",
          logsBloom: "0x" + "00".repeat(256),
          contractAddress: null,
        };
      }
      throw new Error(`unexpected ${method}`);
    });
    const router = new PropAmmRouter(
      ContractClient.fromClients({
        publicClient: createPublicClient({ chain: mainnet, transport: rpc.transport }),
        walletClient: createWalletClient({
          chain: mainnet,
          transport: rpc.transport,
          account: SENDER,
        }),
      }),
      ROUTER,
    );
    const result = await router.swapAndWait(
      {
        tokenIn: USDC,
        tokenOut: WETH,
        amountIn: 5n,
        amountOutMin: 1n,
        recipient: SENDER,
        deadline: 99n,
      },
      { frontendFee: FEE_10 },
    );
    assert.deepEqual(result.fee, expected(logs).fee);
    assert.ok(!rpc.methods().includes("eth_getTransactionByHash"), rpc.methods().join(", "));
  });
});

describe("swapSplit sends", () => {
  const MIN_OUT = 0x0123456789abcdef0123456789abcdefn;
  const params = {
    tokenIn: USDC,
    tokenOut: WETH,
    amountIn: 5n,
    amountOutMin: MIN_OUT,
    recipient: SENDER,
    deadline: 99n,
  };

  function sender() {
    const sent = [];
    const rpc = recording((method, params_) => {
      if (method === "eth_chainId") return "0x1";
      if (method === "eth_call") return word(123n);
      if (method === "eth_sendTransaction") {
        sent.push(params_[0]);
        return "0x" + "11".repeat(32);
      }
      throw new Error(`unexpected ${method}`);
    });
    const router = new PropAmmRouter(
      ContractClient.fromClients({
        publicClient: createPublicClient({ chain: mainnet, transport: rpc.transport }),
        walletClient: createWalletClient({
          chain: mainnet,
          transport: rpc.transport,
          account: SENDER,
        }),
      }),
      ROUTER,
    );
    return { router, sent };
  }
  const amountOutMinWord = (data) => data.slice(2 + 8 + 3 * 64, 2 + 8 + 4 * 64);

  test("swapSplitV1: calldata carries the exact amountOutMin, default gas 7,400,000", async () => {
    const { router, sent } = sender();
    await router.swapSplit(params);
    const call = decodeFunctionData({ abi: propAmmRouterAbi, data: sent[0].data });
    assert.equal(call.functionName, "swapSplitV1");
    assert.deepEqual(call.args, [USDC, WETH, 5n, MIN_OUT, getAddress(SENDER), 99n]);
    assert.equal(amountOutMinWord(sent[0].data), MIN_OUT.toString(16).padStart(64, "0"));
    assert.equal(BigInt(sent[0].gas), 7_400_000n);
    assert.equal(sent[0].value, undefined);
    assert.equal(sent[0].to.toLowerCase(), ROUTER);
  });
  test("swapSplitWithFeeV1: calldata carries the exact amountOutMin and fee, default gas 7,500,000", async () => {
    const { router, sent } = sender();
    await router.swapSplit(params, { frontendFee: FEE_10 });
    const call = decodeFunctionData({ abi: propAmmRouterAbi, data: sent[0].data });
    assert.equal(call.functionName, "swapSplitWithFeeV1");
    assert.deepEqual(call.args, [USDC, WETH, 5n, MIN_OUT, getAddress(SENDER), 99n, FEE_10]);
    assert.equal(amountOutMinWord(sent[0].data), MIN_OUT.toString(16).padStart(64, "0"));
    assert.equal(BigInt(sent[0].gas), 7_500_000n);
  });
  test("ETH input attaches the value; an explicit gas limit wins", async () => {
    const { router, sent } = sender();
    await router.swapSplit({ ...params, tokenIn: ETH_SENTINEL }, { gasLimit: 12_000_000n });
    assert.equal(BigInt(sent[0].value), 5n);
    assert.equal(BigInt(sent[0].gas), 12_000_000n);
  });
  test("gasLimitForSplit and the gas table", () => {
    const { router } = sender();
    assert.equal(GAS_LIMIT_BY_FUNCTION.swapSplitV1, 7_400_000n);
    assert.equal(GAS_LIMIT_BY_FUNCTION.swapSplitWithFeeV1, 7_500_000n);
    assert.equal(router.gasLimitForSplit(), 7_400_000n);
    assert.equal(router.gasLimitForSplit({ frontendFee: FEE_10 }), 7_500_000n);
    assert.equal(router.gasLimitForSplit({ frontendFee: FEE_10, gasLimit: 7n }), 7n);
  });
  test("an invalid fee is rejected before sending", async () => {
    const { router, sent } = sender();
    await assert.rejects(
      router.swapSplit(params, { frontendFee: { bps: 0, recipient: DEAD } }),
      RangeError,
    );
    await assert.rejects(
      router.swapSplit(params, { frontendFee: { bps: 101, recipient: DEAD } }),
      RangeError,
    );
    assert.equal(sent.length, 0);
  });
});
