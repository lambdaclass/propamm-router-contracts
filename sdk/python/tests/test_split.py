"""Split-swap (multi-leg) bindings, against real ``eth_simulateV1`` results.

``fixtures/split_simulate.json`` holds mainnet simulations of ``swapSplitV1``
and ``swapSplitWithFeeV1`` (50,000 USDC -> WETH, two legs: Kaliber, then the
Uniswap remainder). Their logs include token transfers and the venue's own
events, so the router-address and event filters are exercised. Expected legs
and amounts below are literals read off those logs, not recomputed by the
decoder under test.
"""

from __future__ import annotations

import json
import time
from pathlib import Path

import pytest
from eth_abi import decode as abi_decode
from eth_abi import encode as abi_encode
from eth_utils import function_signature_to_4byte_selector, to_checksum_address
from hexbytes import HexBytes

from propamm.client import GAS_LIMIT_BY_FUNCTION, ContractClient
from propamm.common.pamms import KALIBER
from propamm.common.tokens import ETH_SENTINEL, USDC, WETH
from propamm.error import (
    ClientError,
    InvalidInputError,
    MissingEventError,
    RevertError,
    TransactionRevertedError,
)
from propamm.overrides import OverridesSnapshot, OverridesSource, to_state_override
from propamm.router import (
    FeeCharged,
    FrontendFee,
    PropAmmRouter,
    QuoteOptions,
    SplitLeg,
    SplitQuoteOptions,
    SplitSwapOptions,
    SwapParams,
)

FIXTURES = json.loads((Path(__file__).parent / "fixtures" / "split_simulate.json").read_text())
PLAIN = FIXTURES["plain"]
WITH_FEE = FIXTURES["with_fee"]

ROUTER = to_checksum_address(PLAIN["router"])
SENDER = to_checksum_address(PLAIN["sender"])
UNISWAP_FALLBACK = to_checksum_address("0x68b3465833fb72a70ecdf485e0e4c7bd8665fc45")
FEE_RECIPIENT = to_checksum_address("0x000000000000000000000000000000000000dEaD")
AMOUNT_IN = 50_000_000_000

EXPECTED_LEGS = [
    SplitLeg(venue=KALIBER, amount_in=6_250_000_000, amount_out=4_457_118_750_000_000_000),
    SplitLeg(
        venue=UNISWAP_FALLBACK, amount_in=43_750_000_000, amount_out=31_139_473_319_797_466_126
    ),
]
PLAIN_AMOUNT_OUT = 35_596_592_069_797_466_126
FEE_AMOUNT = 35_596_592_069_797_466
WITH_FEE_AMOUNT_OUT = 35_560_995_477_727_668_660
GAS_USED = {"plain": 2_719_717, "with_fee": 2_739_855}

# The fixtures' calldata carries deadline 0x6b22da39; pinning the snapshot's
# block time 3600s earlier makes quote_split encode byte-identical calldata.
BLOCK_TIME = 0x6B22DA39 - 3600
BLOCK_NUMBER = 26_637_540
SNAPSHOT = OverridesSnapshot(
    block_number=BLOCK_NUMBER,
    slot=None,
    timestamp_ns=BLOCK_TIME * 1_000_000_000,
    per_pamm={KALIBER.lower(): {KALIBER.lower(): {1: 42}}},
)

SWAP_TYPES = ["address", "address", "uint256", "uint256", "address", "uint256"]
FEE_TOPIC = "0x20b4490159bccc78b6f4aa46794ca098a2402162c9aefbb7c09adf3fa16aff5f"


class StaticSource(OverridesSource):
    def __init__(self, snapshot: OverridesSnapshot | None) -> None:
        self.snapshot = snapshot

    async def get_overrides(self) -> OverridesSnapshot | None:
        return self.snapshot


class FakeProvider:
    """Stands in for the HTTP transport: records requests, replays one response."""

    def __init__(self, response: dict) -> None:
        self.response = response
        self.requests: list[tuple[str, list]] = []

    async def make_request(self, method: str, params: list) -> dict:
        self.requests.append((method, params))
        return self.response


def _router(response=None, *, snapshot=SNAPSHOT, signer=None):
    client = ContractClient("http://127.0.0.1:1")
    client.account = signer
    provider = FakeProvider(response or {})
    client.w3.provider.make_request = provider.make_request
    return PropAmmRouter(client, ROUTER, overrides=StaticSource(snapshot)), provider


def _simulated(*calls: dict) -> dict:
    return {
        "jsonrpc": "2.0",
        "id": 1,
        "result": [{"number": hex(BLOCK_NUMBER), "calls": list(calls)}],
    }


def _erc20_response(fixture: dict) -> dict:
    return _simulated(FIXTURES["approve_ok"], FIXTURES["approve_ok"], fixture["call"])


def _approve_data(amount: int) -> str:
    selector = function_signature_to_4byte_selector("approve(address,uint256)")
    return "0x" + (selector + abi_encode(["address", "uint256"], [ROUTER, amount])).hex()


def _swap_args(data: str) -> list:
    raw = bytes.fromhex(data[2:])
    assert raw[:4] == function_signature_to_4byte_selector(
        "swapSplitV1(address,address,uint256,uint256,address,uint256)"
    )
    return list(abi_decode(SWAP_TYPES, raw[4:]))


def _receipt(logs: list[dict], status: int = 1) -> dict:
    """A receipt shaped like web3's: checksum addresses, ``HexBytes`` topics and data."""
    return {
        "status": status,
        "logs": [
            {
                "address": to_checksum_address(log["address"]),
                "topics": [HexBytes(topic) for topic in log["topics"]],
                "data": HexBytes(log["data"]),
            }
            for log in logs
        ],
    }


def _tx(function: str, to: str = ROUTER) -> dict:
    """A mined transaction calling ``function`` (only the selector matters)."""
    return {
        "to": to,
        "input": HexBytes(function_signature_to_4byte_selector(function) + b"\0" * 32),
    }


SWAP_V1 = "swapV1(address,address,uint256,uint256,address,uint256)"
SWAP_WITH_FEE_V1 = "swapWithFeeV1(address,address,uint256,uint256,address,uint256,(uint16,address))"
SPLIT_V1 = "swapSplitV1(address,address,uint256,uint256,address,uint256)"
SPLIT_WITH_FEE_V1 = (
    "swapSplitWithFeeV1(address,address,uint256,uint256,address,uint256,(uint16,address))"
)


def _waiting_router(receipt: dict, tx: dict | None = None) -> PropAmmRouter:
    router, _ = _router()

    async def wait_for_transaction(tx_hash):
        return receipt

    async def get_transaction(tx_hash):
        return tx if tx is not None else _tx(SPLIT_WITH_FEE_V1)

    router.client.wait_for_transaction = wait_for_transaction
    router.client.get_transaction = get_transaction
    return router


def _with_word(log: dict, index: int, word: str) -> dict:
    """``log`` with its ``index``-th data word replaced by ``word`` (64 hex chars)."""
    data = log["data"]
    start = 2 + 64 * index
    return {**log, "data": data[:start] + word + data[start + 64 :]}


def _with_topic(log: dict, index: int, topic: str) -> dict:
    topics = list(log["topics"])
    topics[index] = topic
    return {**log, "topics": topics}


def _router_swapped_indexes(logs: list[dict]) -> list[int]:
    swapped_topic = "0xfc01a2d4af46d04923f77211f1c96af350517eee1a9fc8fd3e7e1a8b78bab17f"
    return [
        i
        for i, log in enumerate(logs)
        if log["address"].lower() == ROUTER.lower() and log["topics"][0] == swapped_topic
    ]


# ------ Log decoding ------


@pytest.mark.parametrize(
    ("name", "fee"),
    [("plain", None), ("with_fee", FeeCharged(recipient=FEE_RECIPIENT, amount=FEE_AMOUNT))],
)
def test_split_logs_decode_into_ordered_legs_and_fee(name, fee):
    fixture = FIXTURES[name]
    router, _ = _router()
    legs, recipient, charged = router._split_outcome(fixture["call"]["logs"])

    assert legs == EXPECTED_LEGS
    assert recipient == SENDER
    assert charged == fee
    assert sum(leg.amount_in for leg in legs) == fixture["amount_in"] == AMOUNT_IN
    net = sum(leg.amount_out for leg in legs) - (charged.amount if charged else 0)
    assert net == int(fixture["call"]["returnData"], 16)


def test_split_logs_ignore_router_events_from_other_contracts():
    logs = PLAIN["call"]["logs"]
    impostor = {**logs[_router_swapped_indexes(logs)[0]], "address": "0x" + "ab" * 20}
    router, _ = _router()

    legs, _, _ = router._split_outcome([impostor, *logs, impostor])

    assert legs == EXPECTED_LEGS


OTHER_ADDRESS_WORD = "00" * 12 + "ab" * 20


@pytest.mark.parametrize(
    "tamper",
    [
        lambda log: _with_topic(log, 1, "0x" + OTHER_ADDRESS_WORD),
        lambda log: _with_topic(log, 2, "0x" + OTHER_ADDRESS_WORD),
        lambda log: _with_topic(log, 3, "0x" + OTHER_ADDRESS_WORD),
        lambda log: _with_word(log, 2, OTHER_ADDRESS_WORD),
    ],
    ids=["sender", "tokenIn", "tokenOut", "recipient"],
)
def test_split_logs_refuse_legs_of_different_swaps(tamper):
    logs = PLAIN["call"]["logs"]
    second = _router_swapped_indexes(logs)[1]
    router, _ = _router()

    with pytest.raises(InvalidInputError, match="more than one swap"):
        router._split_outcome([*logs[:second], tamper(logs[second]), *logs[second + 1 :]])


def test_split_logs_refuse_two_fee_events():
    logs = WITH_FEE["call"]["logs"]
    [fee_log] = [log for log in logs if log["topics"][0] == FEE_TOPIC]
    router, _ = _router()

    with pytest.raises(InvalidInputError, match="FrontendFeeCharged"):
        router._split_outcome([*logs, fee_log])


# ------ quote_split ------


@pytest.mark.parametrize(
    ("name", "fee", "amount_out"),
    [
        ("plain", None, PLAIN_AMOUNT_OUT),
        ("with_fee", FrontendFee(bps=10, recipient=FEE_RECIPIENT), WITH_FEE_AMOUNT_OUT),
    ],
)
async def test_quote_split_simulates_approvals_then_the_swap(name, fee, amount_out):
    fixture = FIXTURES[name]
    router, provider = _router(_erc20_response(fixture))

    quote = await router.quote_split(
        USDC, WETH, AMOUNT_IN, SplitQuoteOptions(account=SENDER, frontend_fee=fee)
    )

    assert quote.amount_out == amount_out
    assert quote.legs == EXPECTED_LEGS
    assert quote.gas_used == GAS_USED[name]
    assert quote.block_number == BLOCK_NUMBER

    [(method, params)] = provider.requests
    assert method == "eth_simulateV1"
    payload, base = params
    assert base == hex(BLOCK_NUMBER - 1)
    assert payload["validation"] is False
    [block] = payload["blockStateCalls"]
    assert block["blockOverrides"] == {"number": hex(BLOCK_NUMBER), "time": hex(BLOCK_TIME)}
    quote_overrides = await router._resolve_overrides(QuoteOptions(overrides=SNAPSHOT))
    assert block["stateOverrides"] == quote_overrides["state_override"]
    assert block["stateOverrides"] == to_state_override(SNAPSHOT)

    reset, approve, swap = block["calls"]
    assert [call["from"] for call in block["calls"]] == [SENDER] * 3
    assert all("value" not in call for call in block["calls"])
    assert (reset["to"], reset["data"]) == (USDC, _approve_data(0))
    assert (approve["to"], approve["data"]) == (USDC, _approve_data(AMOUNT_IN))
    assert swap["to"] == ROUTER
    assert swap["data"] == fixture["calldata"]


async def test_quote_split_eth_input_sends_only_the_swap_with_value():
    amount_in = 10**18
    router, provider = _router(_simulated(PLAIN["call"]))

    await router.quote_split(ETH_SENTINEL, USDC, amount_in, SplitQuoteOptions(account=SENDER))

    [(_, [payload, _])] = provider.requests
    [swap] = payload["blockStateCalls"][0]["calls"]
    assert swap["to"] == ROUTER
    assert swap["from"] == SENDER
    assert swap["value"] == hex(amount_in)
    assert _swap_args(swap["data"]) == [
        ETH_SENTINEL.lower(),
        USDC.lower(),
        amount_in,
        0,
        SENDER.lower(),
        BLOCK_TIME + 3600,
    ]


@pytest.mark.parametrize("opts", [{"overrides": None}, {}], ids=["overrides=None", "no-snapshot"])
async def test_quote_split_without_a_snapshot_sends_no_overrides(opts):
    router, provider = _router(_erc20_response(PLAIN), snapshot=None)

    before = int(time.time())
    quote = await router.quote_split(
        USDC, WETH, AMOUNT_IN, SplitQuoteOptions(account=SENDER, **opts)
    )
    after = int(time.time())

    assert quote.block_number is None
    [(_, [payload, base])] = provider.requests
    assert base == "latest"
    [block] = payload["blockStateCalls"]
    assert "blockOverrides" not in block
    assert "stateOverrides" not in block
    deadline = _swap_args(block["calls"][-1]["data"])[-1]
    assert before + 3600 <= deadline <= after + 3600


async def test_quote_split_without_a_snapshot_block_number_builds_on_latest():
    snapshot = OverridesSnapshot(
        block_number=None, slot=None, timestamp_ns=BLOCK_TIME * 1_000_000_000, per_pamm={}
    )
    router, provider = _router(_erc20_response(PLAIN), snapshot=snapshot)

    quote = await router.quote_split(USDC, WETH, AMOUNT_IN, SplitQuoteOptions(account=SENDER))

    assert quote.block_number is None
    [(_, [payload, base])] = provider.requests
    assert base == "latest"
    [block] = payload["blockStateCalls"]
    assert block["blockOverrides"] == {"time": hex(BLOCK_TIME)}
    assert block["stateOverrides"] == to_state_override(snapshot)


async def test_quote_split_defaults_the_account_to_the_signer():
    router, provider = _router(_erc20_response(PLAIN))
    router.client.account = type("Signer", (), {"address": SENDER})()

    await router.quote_split(USDC, WETH, AMOUNT_IN)

    [(_, [payload, _])] = provider.requests
    calls = payload["blockStateCalls"][0]["calls"]
    assert [call["from"] for call in calls] == [SENDER] * 3
    assert _swap_args(calls[-1]["data"])[4] == SENDER.lower()


async def test_quote_split_raises_the_named_revert_of_the_swap():
    response = _simulated(FIXTURES["approve_ok"], FIXTURES["approve_ok"], FIXTURES["reverted_swap"])
    router, _ = _router(response)

    with pytest.raises(RevertError) as raised:
        await router.quote_split(USDC, WETH, AMOUNT_IN, SplitQuoteOptions(account=SENDER))

    assert raised.value.message == "IdenticalTokens()"
    assert raised.value.data == bytes.fromhex("5c6d7b73")


async def test_quote_split_names_an_rpc_without_eth_simulate():
    response = {"jsonrpc": "2.0", "id": 1, "error": {"code": -32601, "message": "Method not found"}}
    router, _ = _router(response)

    with pytest.raises(ClientError, match="does not support eth_simulateV1"):
        await router.quote_split(USDC, WETH, AMOUNT_IN, SplitQuoteOptions(account=SENDER))


async def test_quote_split_surfaces_other_rpc_errors_as_client_errors():
    response = {"jsonrpc": "2.0", "id": 1, "error": {"code": -32000, "message": "node exploded"}}
    router, _ = _router(response)

    with pytest.raises(ClientError, match="node exploded") as raised:
        await router.quote_split(USDC, WETH, AMOUNT_IN, SplitQuoteOptions(account=SENDER))
    assert not isinstance(raised.value, RevertError)


async def test_quote_split_rejects_a_call_count_mismatch():
    router, _ = _router(_simulated(PLAIN["call"]))

    with pytest.raises(ClientError, match="1 call results for 3 calls"):
        await router.quote_split(USDC, WETH, AMOUNT_IN, SplitQuoteOptions(account=SENDER))


async def test_quote_split_fails_when_the_swap_emits_no_swapped_event():
    no_router_logs = [
        log for log in PLAIN["call"]["logs"] if log["address"].lower() != ROUTER.lower()
    ]
    swap = {**PLAIN["call"], "logs": no_router_logs}
    router, _ = _router(_simulated(FIXTURES["approve_ok"], FIXTURES["approve_ok"], swap))

    with pytest.raises(ClientError, match="no router Swapped event"):
        await router.quote_split(USDC, WETH, AMOUNT_IN, SplitQuoteOptions(account=SENDER))


async def test_quote_split_rejects_undecodable_return_data():
    swap = {**PLAIN["call"], "returnData": "0x"}
    router, _ = _router(_simulated(FIXTURES["approve_ok"], FIXTURES["approve_ok"], swap))

    with pytest.raises(ClientError, match="returned 0 bytes"):
        await router.quote_split(USDC, WETH, AMOUNT_IN, SplitQuoteOptions(account=SENDER))


@pytest.mark.parametrize("name", ["plain", "with_fee"])
async def test_quote_split_rejects_a_return_value_its_legs_do_not_add_up_to(name):
    fixture = FIXTURES[name]
    off_by_one = "0x" + format(int(fixture["call"]["returnData"], 16) + 1, "064x")
    swap = {**fixture["call"], "returnData": off_by_one}
    router, _ = _router(_simulated(FIXTURES["approve_ok"], FIXTURES["approve_ok"], swap))

    with pytest.raises(ClientError, match="but its legs net"):
        await router.quote_split(USDC, WETH, AMOUNT_IN, SplitQuoteOptions(account=SENDER))


async def test_quote_split_needs_an_account():
    router, provider = _router(_erc20_response(PLAIN))

    with pytest.raises(InvalidInputError, match="account"):
        await router.quote_split(USDC, WETH, AMOUNT_IN)
    assert provider.requests == []


async def test_quote_split_rejects_an_invalid_fee_before_simulating():
    router, provider = _router(_erc20_response(WITH_FEE))
    opts = SplitQuoteOptions(account=SENDER, frontend_fee=FrontendFee(bps=0, recipient=SENDER))

    with pytest.raises(InvalidInputError, match="fee bps"):
        await router.quote_split(USDC, WETH, AMOUNT_IN, opts)
    assert provider.requests == []


# ------ swap_split / gas limits ------


def _sending_router():
    router, _ = _router()
    sent = []

    async def send(function, value=None, gas_limit=None):
        sent.append((function.fn_name, function.args, value, gas_limit))
        return "0xhash"

    router.client.send = send
    return router, sent


def _params(token_in: str = USDC) -> SwapParams:
    return SwapParams(
        token_in=token_in,
        token_out=WETH,
        amount_in=AMOUNT_IN,
        amount_out_min=1,
        recipient=SENDER,
        deadline=2_000_000_000,
    )


async def test_swap_split_sends_the_plain_split_with_its_gas_limit():
    router, sent = _sending_router()

    assert await router.swap_split(_params()) == "0xhash"

    [(fn_name, args, value, gas_limit)] = sent
    assert fn_name == "swapSplitV1"
    assert list(args) == [USDC, WETH, AMOUNT_IN, 1, SENDER, 2_000_000_000]
    assert value is None
    assert gas_limit == GAS_LIMIT_BY_FUNCTION["swapSplitV1"]


async def test_swap_split_with_a_fee_sends_the_fee_split_with_its_gas_limit():
    router, sent = _sending_router()
    opts = SplitSwapOptions(frontend_fee=FrontendFee(bps=10, recipient=FEE_RECIPIENT.lower()))

    await router.swap_split(_params(), opts)

    [(fn_name, args, _, gas_limit)] = sent
    assert fn_name == "swapSplitWithFeeV1"
    assert args[-1] == (10, FEE_RECIPIENT)
    assert gas_limit == GAS_LIMIT_BY_FUNCTION["swapSplitWithFeeV1"]


@pytest.mark.parametrize("fee", [None, FrontendFee(bps=10, recipient=FEE_RECIPIENT)])
async def test_swap_split_explicit_gas_limit_wins(fee):
    router, sent = _sending_router()
    opts = SplitSwapOptions(frontend_fee=fee, gas_limit=123_456)

    await router.swap_split(_params(), opts)

    assert sent[0][3] == 123_456
    assert router.gas_limit_for_split(opts) == 123_456


async def test_swap_split_eth_input_attaches_the_value():
    router, sent = _sending_router()

    await router.swap_split(_params(ETH_SENTINEL))

    assert sent[0][2] == AMOUNT_IN


def test_gas_limit_for_split_picks_the_split_entries():
    router, _ = _router()
    with_fee = SplitSwapOptions(frontend_fee=FrontendFee(bps=10, recipient=FEE_RECIPIENT))

    assert router.gas_limit_for_split() == GAS_LIMIT_BY_FUNCTION["swapSplitV1"]
    assert router.gas_limit_for_split(with_fee) == GAS_LIMIT_BY_FUNCTION["swapSplitWithFeeV1"]


@pytest.mark.parametrize(
    "fee",
    [
        FrontendFee(bps=0, recipient=FEE_RECIPIENT),
        FrontendFee(bps=101, recipient=FEE_RECIPIENT),
        FrontendFee(bps=10, recipient="0x0000000000000000000000000000000000000000"),
        FrontendFee(bps=10, recipient="0x1234"),
    ],
)
async def test_swap_split_rejects_an_invalid_fee_before_sending(fee):
    router, sent = _sending_router()

    with pytest.raises(InvalidInputError):
        await router.swap_split(_params(), SplitSwapOptions(frontend_fee=fee))
    assert sent == []


# ------ wait_for_split_swap / wait_for_swap ------


async def test_wait_for_split_swap_decodes_every_leg_and_the_fee():
    router = _waiting_router(_receipt(WITH_FEE["call"]["logs"]))

    result = await router.wait_for_split_swap("0xabc")

    assert result.hash == "0xabc"
    assert result.legs == EXPECTED_LEGS
    assert result.amount_in == AMOUNT_IN
    assert result.amount_out == WITH_FEE_AMOUNT_OUT
    assert result.recipient == SENDER
    assert result.fee == FeeCharged(recipient=FEE_RECIPIENT, amount=FEE_AMOUNT)


async def test_wait_for_split_swap_without_a_fee():
    router = _waiting_router(_receipt(PLAIN["call"]["logs"]))

    result = await router.wait_for_split_swap("0xabc")

    assert result.amount_out == PLAIN_AMOUNT_OUT
    assert result.fee is None


async def test_wait_for_split_swap_raises_on_a_reverted_receipt():
    router = _waiting_router(_receipt(PLAIN["call"]["logs"], status=0))

    with pytest.raises(TransactionRevertedError):
        await router.wait_for_split_swap("0xabc")


async def test_wait_for_split_swap_raises_without_router_swapped_logs():
    logs = [log for log in PLAIN["call"]["logs"] if log["address"].lower() != ROUTER.lower()]
    router = _waiting_router(_receipt(logs))

    with pytest.raises(MissingEventError):
        await router.wait_for_split_swap("0xabc")


async def test_wait_for_swap_refuses_a_receipt_with_several_swapped_events():
    logs = PLAIN["call"]["logs"]
    assert len(_router_swapped_indexes(logs)) == 2
    router = _waiting_router(_receipt(logs), _tx(SWAP_V1, to="0x" + "cd" * 20))

    with pytest.raises(InvalidInputError, match="wait_for_split_swap"):
        await router.wait_for_swap("0xabc")


def _one_leg_with_fee_logs() -> list[dict]:
    logs = WITH_FEE["call"]["logs"]
    second_leg = _router_swapped_indexes(logs)[1]
    return logs[:second_leg] + logs[second_leg + 1 :]


@pytest.mark.parametrize("function", [SPLIT_V1, SPLIT_WITH_FEE_V1])
async def test_wait_for_swap_refuses_a_direct_split_call_even_with_one_leg(function):
    router = _waiting_router(_receipt(_one_leg_with_fee_logs()), _tx(function))

    with pytest.raises(InvalidInputError, match="wait_for_split_swap"):
        await router.wait_for_swap("0xabc")


async def test_wait_for_swap_cannot_spot_a_one_leg_split_routed_through_another_contract():
    """Documented limitation: only direct router calls are recognised as splits."""
    router = _waiting_router(
        _receipt(_one_leg_with_fee_logs()), _tx(SPLIT_WITH_FEE_V1, to="0x" + "cd" * 20)
    )

    result = await router.wait_for_swap("0xabc")

    assert result.amount_out == EXPECTED_LEGS[0].amount_out


async def test_swap_and_wait_does_not_fetch_the_transaction():
    router = _waiting_router(_receipt(_one_leg_with_fee_logs()))

    async def get_transaction(tx_hash):
        raise AssertionError("swap_and_wait knows the function it sent")

    async def swap(params, opts=None):
        return "0xabc"

    router.client.get_transaction = get_transaction
    router.swap = swap

    result = await router.swap_and_wait(_params(USDC))

    assert result.amount_out == EXPECTED_LEGS[0].amount_out
    assert result.fee == FeeCharged(recipient=FEE_RECIPIENT, amount=FEE_AMOUNT)


async def test_wait_for_swap_decodes_a_single_leg_and_its_fee():
    router = _waiting_router(_receipt(_one_leg_with_fee_logs()), _tx(SWAP_WITH_FEE_V1))

    result = await router.wait_for_swap("0xabc")

    first = EXPECTED_LEGS[0]
    assert (result.amount_in, result.amount_out) == (first.amount_in, first.amount_out)
    assert result.executed_venue == KALIBER
    assert result.recipient == SENDER
    assert result.fee == FeeCharged(recipient=FEE_RECIPIENT, amount=FEE_AMOUNT)
