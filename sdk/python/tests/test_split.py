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
from propamm.common.tokens import ETH_SENTINEL, USDC, USDT, WETH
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
ETH_IN = FIXTURES["eth_in"]
ETH_OUT_FEE = FIXTURES["eth_out_fee"]

ROUTER = to_checksum_address(PLAIN["router"])
SENDER = to_checksum_address(PLAIN["sender"])
UNISWAP_FALLBACK = to_checksum_address("0x68b3465833fb72a70ecdf485e0e4c7bd8665fc45")
FEE_RECIPIENT = to_checksum_address("0x000000000000000000000000000000000000dEaD")
MY_FEE = FrontendFee(bps=10, recipient=FEE_RECIPIENT)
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
SWAPPED_TOPIC = "0xfc01a2d4af46d04923f77211f1c96af350517eee1a9fc8fd3e7e1a8b78bab17f"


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


def _simulated(*calls: dict, number: int = BLOCK_NUMBER, timestamp: int = BLOCK_TIME) -> dict:
    block = {"number": hex(number), "timestamp": hex(timestamp), "calls": list(calls)}
    return {"jsonrpc": "2.0", "id": 1, "result": [block]}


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


def _waiting_router(receipt: dict) -> PropAmmRouter:
    router, _ = _router()

    async def wait_for_transaction(tx_hash):
        return receipt

    router.client.wait_for_transaction = wait_for_transaction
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
    return [
        i
        for i, log in enumerate(logs)
        if log["address"].lower() == ROUTER.lower() and log["topics"][0] == SWAPPED_TOPIC
    ]


# ------ Log decoding ------


FEE_EVENT = {
    "feeRecipient": FEE_RECIPIENT.lower(),
    "tokenOut": WETH.lower(),
    "feeAmount": FEE_AMOUNT,
    "payer": SENDER.lower(),
}


@pytest.mark.parametrize(("name", "fee"), [("plain", None), ("with_fee", FEE_EVENT)])
def test_split_logs_decode_into_ordered_legs_and_fee(name, fee):
    fixture = FIXTURES[name]
    router, _ = _router()
    legs, shared, fee_event = router._split_outcome(fixture["call"]["logs"])

    assert legs == EXPECTED_LEGS
    assert (shared["sender"], shared["tokenIn"], shared["tokenOut"], shared["recipient"]) == (
        SENDER.lower(),
        USDC.lower(),
        WETH.lower(),
        SENDER.lower(),
    )
    assert fee_event == fee
    assert sum(leg.amount_in for leg in legs) == fixture["amount_in"] == AMOUNT_IN
    net = sum(leg.amount_out for leg in legs) - (fee_event["feeAmount"] if fee_event else 0)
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


def _one_leg_logs(fixture: dict) -> list[dict]:
    """``fixture``'s logs without its second (Uniswap) leg."""
    logs = fixture["call"]["logs"]
    second_leg = _router_swapped_indexes(logs)[1]
    return logs[:second_leg] + logs[second_leg + 1 :]


def _regular_fee_swap_logs() -> list[dict]:
    """The one-leg fee logs reordered as a regular fee swap emits them: fee, then Swapped."""
    logs = _one_leg_logs(WITH_FEE)
    [fee_index] = [i for i, log in enumerate(logs) if log["topics"][0] == FEE_TOPIC]
    [swapped_index] = _router_swapped_indexes(logs)
    reordered = [log for i, log in enumerate(logs) if i != fee_index]
    reordered.insert(swapped_index, logs[fee_index])
    return reordered


def test_split_logs_refuse_a_fee_charged_before_a_swapped():
    router, _ = _router()

    with pytest.raises(InvalidInputError, match="precedes a Swapped"):
        router._split_outcome(_regular_fee_swap_logs())


def test_split_logs_refuse_two_splits_in_one_transaction():
    logs = WITH_FEE["call"]["logs"]
    router, _ = _router()

    with pytest.raises(InvalidInputError, match="FrontendFeeCharged"):
        router._split_outcome([*logs, *logs])


def _short(log: dict) -> dict:
    return {**log, "data": log["data"][: 2 + 32]}


def _trailing_word(log: dict) -> dict:
    return {**log, "data": log["data"] + "00" * 32}


def _extra_topic(log: dict) -> dict:
    return {**log, "topics": [*log["topics"], "0x" + "00" * 32]}


def _missing_topic(log: dict) -> dict:
    return {**log, "topics": log["topics"][:-1]}


def _tampered(logs: list[dict], topic0: str, tamper=_short) -> list[dict]:
    """``logs`` with every router log of ``topic0`` passed through ``tamper``."""
    return [
        tamper(log)
        if log["address"].lower() == ROUTER.lower() and log["topics"][0] == topic0
        else log
        for log in logs
    ]


@pytest.mark.parametrize("tamper", [_short, _trailing_word, _extra_topic, _missing_topic])
@pytest.mark.parametrize(
    ("topic0", "event"), [(SWAPPED_TOPIC, "Swapped"), (FEE_TOPIC, "FrontendFeeCharged")]
)
def test_split_logs_refuse_a_malformed_router_event(topic0, event, tamper):
    router, _ = _router()

    with pytest.raises(ClientError, match=f"malformed {event} log"):
        router._split_outcome(_tampered(WITH_FEE["call"]["logs"], topic0, tamper))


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
    holder = to_checksum_address(ETH_IN["sender"])
    router, provider = _router(_simulated(ETH_IN["call"]))

    quote = await router.quote_split(
        ETH_SENTINEL, USDC, ETH_IN["amount_in"], SplitQuoteOptions(account=holder)
    )

    assert quote.amount_out == 1_406_716_612
    assert quote.legs == [
        SplitLeg(venue=UNISWAP_FALLBACK, amount_in=10**18, amount_out=1_406_716_612)
    ]
    [(_, [payload, _])] = provider.requests
    [swap] = payload["blockStateCalls"][0]["calls"]
    assert swap["to"] == ROUTER
    assert swap["from"] == holder
    assert swap["value"] == hex(10**18)
    assert _swap_args(swap["data"]) == [
        ETH_SENTINEL.lower(),
        USDC.lower(),
        10**18,
        0,
        holder.lower(),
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


def _with_return(fixture: dict, value: int) -> dict:
    return {**fixture["call"], "returnData": "0x" + format(value, "064x")}


ETH_OUT_HOLDER = to_checksum_address(ETH_OUT_FEE["sender"])
ETH_OUT_GROSS = 35_516_939_896_803_561_861
ETH_OUT_FEE_AMOUNT = 35_516_939_896_803_561
ETH_OUT_NET = 35_481_422_956_906_758_300


async def _quote_eth_out(swap: dict):
    router, _ = _router(_simulated(FIXTURES["approve_ok"], FIXTURES["approve_ok"], swap))
    fee = ETH_OUT_FEE["fee"]
    opts = SplitQuoteOptions(
        account=ETH_OUT_HOLDER,
        frontend_fee=FrontendFee(bps=fee["bps"], recipient=to_checksum_address(fee["recipient"])),
    )
    return await router.quote_split(USDC, ETH_SENTINEL, ETH_OUT_FEE["amount_in"], opts)


async def test_quote_split_eth_output_with_a_fee_returns_the_legs_net():
    quote = await _quote_eth_out(ETH_OUT_FEE["call"])

    assert ETH_OUT_GROSS * 10 // 10_000 == ETH_OUT_FEE_AMOUNT
    assert ETH_OUT_GROSS - ETH_OUT_FEE_AMOUNT == ETH_OUT_NET
    assert quote.amount_out == ETH_OUT_NET
    assert quote.legs == [
        SplitLeg(venue=UNISWAP_FALLBACK, amount_in=AMOUNT_IN, amount_out=ETH_OUT_GROSS)
    ]


async def test_quote_split_reports_a_return_value_below_the_legs_net():
    """A fee split's ERC-20 output that takes a cut on transfer delivers less than the legs net."""
    swap = _with_return(WITH_FEE, WITH_FEE_AMOUNT_OUT - 5)
    router, _ = _router(_simulated(FIXTURES["approve_ok"], FIXTURES["approve_ok"], swap))

    quote = await router.quote_split(
        USDC, WETH, AMOUNT_IN, SplitQuoteOptions(account=SENDER, frontend_fee=MY_FEE)
    )

    assert quote.amount_out == WITH_FEE_AMOUNT_OUT - 5


@pytest.mark.parametrize("delta", [1, -1], ids=["above", "below"])
async def test_quote_split_requires_the_exact_return_value_of_a_plain_split(delta):
    swap = _with_return(PLAIN, PLAIN_AMOUNT_OUT + delta)
    router, _ = _router(_simulated(FIXTURES["approve_ok"], FIXTURES["approve_ok"], swap))
    relation = "more" if delta > 0 else "less"

    with pytest.raises(ClientError, match=f"{relation} than its legs net"):
        await router.quote_split(USDC, WETH, AMOUNT_IN, SplitQuoteOptions(account=SENDER))


@pytest.mark.parametrize("delta", [1, -1], ids=["above", "below"])
async def test_quote_split_requires_the_exact_return_value_of_an_eth_output(delta):
    swap = _with_return(ETH_OUT_FEE, ETH_OUT_NET + delta)
    relation = "more" if delta > 0 else "less"

    with pytest.raises(ClientError, match=f"{relation} than its legs net"):
        await _quote_eth_out(swap)


async def test_quote_split_rejects_a_fee_split_returning_more_than_its_legs_net():
    swap = _with_return(WITH_FEE, WITH_FEE_AMOUNT_OUT + 1)
    router, _ = _router(_simulated(FIXTURES["approve_ok"], FIXTURES["approve_ok"], swap))

    with pytest.raises(ClientError, match="more than its legs net"):
        await router.quote_split(
            USDC, WETH, AMOUNT_IN, SplitQuoteOptions(account=SENDER, frontend_fee=MY_FEE)
        )


@pytest.mark.parametrize(("bps", "accepted"), [(99, True), (100, False)])
async def test_quote_split_accepts_a_requested_fee_that_floors_to_zero(bps, accepted):
    """The router emits no FrontendFeeCharged when the floored fee is zero."""
    logs = list(FIXTURES["plain"]["call"]["logs"])
    for i in _router_swapped_indexes(logs):
        logs[i] = _with_word(logs[i], 1, format(50, "064x"))
    swap = {**FIXTURES["plain"]["call"], "logs": logs, "returnData": "0x" + format(100, "064x")}
    router, _ = _router(_simulated(FIXTURES["approve_ok"], FIXTURES["approve_ok"], swap))
    opts = SplitQuoteOptions(
        account=SENDER, frontend_fee=FrontendFee(bps=bps, recipient=FEE_RECIPIENT)
    )

    if accepted:
        quote = await router.quote_split(USDC, WETH, AMOUNT_IN, opts)
        assert quote.amount_out == 100
    else:
        with pytest.raises(ClientError, match="FrontendFeeCharged"):
            await router.quote_split(USDC, WETH, AMOUNT_IN, opts)


@pytest.mark.parametrize(
    ("tamper", "fee"),
    [
        (lambda log: _with_topic(log, 2, "0x" + OTHER_ADDRESS_WORD), MY_FEE),
        (lambda log: _with_topic(log, 3, "0x" + OTHER_ADDRESS_WORD), MY_FEE),
        (lambda log: _with_word(log, 0, format(FEE_AMOUNT - 1, "064x")), MY_FEE),
        (lambda log: log, FrontendFee(bps=11, recipient=FEE_RECIPIENT)),
    ],
    ids=["token", "payer", "amount", "bps"],
)
async def test_quote_split_rejects_a_fee_event_of_another_fee(tamper, fee):
    swap = {**WITH_FEE["call"], "logs": _tampered(WITH_FEE["call"]["logs"], FEE_TOPIC, tamper)}
    router, _ = _router(_simulated(FIXTURES["approve_ok"], FIXTURES["approve_ok"], swap))

    with pytest.raises(
        ClientError, match=r"FrontendFeeCharged \(recipient, token, payer, amount\)"
    ):
        await router.quote_split(
            USDC, WETH, AMOUNT_IN, SplitQuoteOptions(account=SENDER, frontend_fee=fee)
        )


async def test_quote_split_accepts_a_bare_hex_fee_recipient():
    router, _ = _router(_erc20_response(WITH_FEE))
    bare = FEE_RECIPIENT.lower().removeprefix("0x")

    quote = await router.quote_split(
        USDC,
        WETH,
        AMOUNT_IN,
        SplitQuoteOptions(account=SENDER, frontend_fee=FrontendFee(bps=10, recipient=bare)),
    )

    assert quote.amount_out == WITH_FEE_AMOUNT_OUT


async def test_wait_for_split_swap_rejects_a_fee_above_the_gross():
    logs = list(WITH_FEE["call"]["logs"])
    fee_index = next(
        i
        for i, log in enumerate(logs)
        if log["address"].lower() == ROUTER.lower() and log["topics"][0] != SWAPPED_TOPIC
    )
    logs[fee_index] = _with_word(logs[fee_index], 0, "ff" * 32)
    router = _waiting_router(_receipt(logs))

    with pytest.raises(ClientError, match="charged a fee"):
        await router.wait_for_split_swap("0xabc")


OTHER_ACCOUNT = to_checksum_address("0x" + "be" * 20)
OTHER_FEE = FrontendFee(bps=10, recipient=OTHER_ACCOUNT)


@pytest.mark.parametrize(
    ("request_args", "fixture", "match"),
    [
        ((ETH_SENTINEL, USDC, AMOUNT_IN, SENDER, None), "plain", "not the requested trade"),
        ((USDC, USDT, AMOUNT_IN, SENDER, None), "plain", "not the requested trade"),
        ((USDC, WETH, AMOUNT_IN, OTHER_ACCOUNT, None), "plain", "not the requested trade"),
        ((USDC, WETH, AMOUNT_IN + 1, SENDER, None), "plain", "legs sell"),
        ((USDC, WETH, AMOUNT_IN, SENDER, MY_FEE), "plain", "FrontendFeeCharged"),
        ((USDC, WETH, AMOUNT_IN, SENDER, None), "with_fee", "FrontendFeeCharged"),
        ((USDC, WETH, AMOUNT_IN, SENDER, OTHER_FEE), "with_fee", "FrontendFeeCharged"),
    ],
    ids=[
        "token_in",
        "token_out",
        "account",
        "amount_in",
        "fee-requested-none-charged",
        "fee-charged-none-requested",
        "fee-recipient",
    ],
)
async def test_quote_split_rejects_a_simulation_of_another_trade(request_args, fixture, match):
    token_in, token_out, amount_in, account, fee = request_args
    calls = [FIXTURES[fixture]["call"]]
    if token_in != ETH_SENTINEL:
        calls = [FIXTURES["approve_ok"], FIXTURES["approve_ok"], *calls]
    router, _ = _router(_simulated(*calls))

    with pytest.raises(ClientError, match=match):
        await router.quote_split(
            token_in, token_out, amount_in, SplitQuoteOptions(account=account, frontend_fee=fee)
        )


async def test_quote_split_rejects_two_splits_in_one_simulated_call():
    logs = PLAIN["call"]["logs"]
    swap = {**PLAIN["call"], "logs": [*logs, *logs]}
    router, _ = _router(_simulated(FIXTURES["approve_ok"], FIXTURES["approve_ok"], swap))

    with pytest.raises(ClientError, match="legs sell"):
        await router.quote_split(USDC, WETH, AMOUNT_IN, SplitQuoteOptions(account=SENDER))


[WITH_FEE_FEE_LOG] = [log for log in WITH_FEE["call"]["logs"] if log["topics"][0] == FEE_TOPIC]


def _split_legs_disagree() -> list[dict]:
    logs = PLAIN["call"]["logs"]
    second = _router_swapped_indexes(logs)[1]
    tampered = _with_topic(logs[second], 1, "0x" + OTHER_ADDRESS_WORD)
    return [*logs[:second], tampered, *logs[second + 1 :]]


@pytest.mark.parametrize(
    ("logs", "fee", "match"),
    [
        (_regular_fee_swap_logs(), MY_FEE, "precedes a Swapped"),
        (_split_legs_disagree(), None, "disagree on sender"),
        ([*WITH_FEE["call"]["logs"], WITH_FEE_FEE_LOG], MY_FEE, "FrontendFeeCharged event, got 2"),
    ],
    ids=["fee-before-swapped", "legs-disagree", "two-fees"],
)
async def test_quote_split_reports_events_of_several_swaps_as_a_client_error(logs, fee, match):
    swap = {**PLAIN["call"], "logs": logs}
    router, _ = _router(_simulated(FIXTURES["approve_ok"], FIXTURES["approve_ok"], swap))

    with pytest.raises(ClientError, match=f"is not one split: .*{match}"):
        await router.quote_split(
            USDC, WETH, AMOUNT_IN, SplitQuoteOptions(account=SENDER, frontend_fee=fee)
        )


@pytest.mark.parametrize(
    ("field", "number", "timestamp"),
    [("number", BLOCK_NUMBER + 1, BLOCK_TIME), ("timestamp", BLOCK_NUMBER, BLOCK_TIME + 1)],
)
async def test_quote_split_rejects_a_simulation_of_another_block(field, number, timestamp):
    approved = [FIXTURES["approve_ok"], FIXTURES["approve_ok"]]
    router, _ = _router(_simulated(*approved, PLAIN["call"], number=number, timestamp=timestamp))

    with pytest.raises(ClientError, match=f"simulated block {field} .*, not the requested"):
        await router.quote_split(USDC, WETH, AMOUNT_IN, SplitQuoteOptions(account=SENDER))


async def test_quote_split_checks_the_timestamp_without_a_block_number_override():
    snapshot = OverridesSnapshot(
        block_number=None, slot=None, timestamp_ns=BLOCK_TIME * 1_000_000_000, per_pamm={}
    )
    approved = [FIXTURES["approve_ok"], FIXTURES["approve_ok"]]
    response = _simulated(*approved, PLAIN["call"], number=10**9, timestamp=BLOCK_TIME + 12)
    router, _ = _router(response, snapshot=snapshot)

    with pytest.raises(ClientError, match="simulated block timestamp .*, not the requested"):
        await router.quote_split(USDC, WETH, AMOUNT_IN, SplitQuoteOptions(account=SENDER))


@pytest.mark.parametrize("field", ["number", "timestamp"])
async def test_quote_split_rejects_a_simulated_block_without_a_header_field(field):
    response = _erc20_response(PLAIN)
    del response["result"][0][field]
    router, _ = _router(response, snapshot=None)

    with pytest.raises(ClientError, match=f"block without a valid {field}"):
        await router.quote_split(USDC, WETH, AMOUNT_IN, SplitQuoteOptions(account=SENDER))


APPROVE_FALSE = {**FIXTURES["approve_ok"], "returnData": "0x" + "00" * 32}
APPROVE_EMPTY = {**FIXTURES["approve_ok"], "returnData": "0x"}


@pytest.mark.parametrize(
    ("reset", "approve", "match"),
    [
        (FIXTURES["reverted_swap"], FIXTURES["approve_ok"], r"approve\(router, 0\) reverted"),
        (
            FIXTURES["approve_ok"],
            FIXTURES["reverted_swap"],
            r"approve\(router, 50000000000\) reverted",
        ),
        (APPROVE_FALSE, FIXTURES["approve_ok"], r"approve\(router, 0\) returned 0x0+, not true"),
        (FIXTURES["approve_ok"], APPROVE_FALSE, r"approve\(router, 50000000000\) returned"),
    ],
    ids=["reset-reverts", "approve-reverts", "reset-false", "approve-false"],
)
async def test_quote_split_requires_both_approvals_to_succeed(reset, approve, match):
    router, _ = _router(_simulated(reset, approve, PLAIN["call"]))

    with pytest.raises(RevertError, match=match):
        await router.quote_split(USDC, WETH, AMOUNT_IN, SplitQuoteOptions(account=SENDER))


async def test_quote_split_accepts_an_approve_that_returns_nothing():
    """USDT's approve returns no data."""
    router, _ = _router(_simulated(APPROVE_EMPTY, APPROVE_EMPTY, PLAIN["call"]))

    quote = await router.quote_split(USDC, WETH, AMOUNT_IN, SplitQuoteOptions(account=SENDER))

    assert quote.amount_out == PLAIN_AMOUNT_OUT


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
        sent.append((function.fn_name, function._encode_transaction_data(), value, gas_limit))
        return "0xhash"

    router.client.send = send
    return router, sent


AMOUNT_OUT_MIN = 35_123_456_789_000_000_000


def _params(token_in: str = USDC) -> SwapParams:
    return SwapParams(
        token_in=token_in,
        token_out=WETH,
        amount_in=AMOUNT_IN,
        amount_out_min=AMOUNT_OUT_MIN,
        recipient=SENDER,
        deadline=2_000_000_000,
    )


def _sent_args(calldata: str, signature: str, types: list[str]) -> list:
    raw = bytes.fromhex(calldata[2:])
    assert raw[:4] == function_signature_to_4byte_selector(signature)
    return list(abi_decode(types, raw[4:]))


async def test_swap_split_sends_the_plain_split_with_its_gas_limit():
    router, sent = _sending_router()

    assert await router.swap_split(_params()) == "0xhash"

    [(fn_name, calldata, value, gas_limit)] = sent
    assert fn_name == "swapSplitV1"
    assert _sent_args(
        calldata, "swapSplitV1(address,address,uint256,uint256,address,uint256)", SWAP_TYPES
    ) == [USDC.lower(), WETH.lower(), AMOUNT_IN, AMOUNT_OUT_MIN, SENDER.lower(), 2_000_000_000]
    assert value is None
    assert gas_limit == 7_400_000


async def test_swap_split_with_a_fee_sends_the_fee_split_with_its_gas_limit():
    router, sent = _sending_router()
    opts = SplitSwapOptions(frontend_fee=FrontendFee(bps=10, recipient=FEE_RECIPIENT.lower()))

    await router.swap_split(_params(), opts)

    [(fn_name, calldata, _, gas_limit)] = sent
    assert fn_name == "swapSplitWithFeeV1"
    assert _sent_args(
        calldata,
        "swapSplitWithFeeV1(address,address,uint256,uint256,address,uint256,(uint16,address))",
        [*SWAP_TYPES, "(uint16,address)"],
    ) == [
        USDC.lower(),
        WETH.lower(),
        AMOUNT_IN,
        AMOUNT_OUT_MIN,
        SENDER.lower(),
        2_000_000_000,
        (10, FEE_RECIPIENT.lower()),
    ]
    assert gas_limit == 7_500_000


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

    assert router.gas_limit_for_split() == 7_400_000
    assert router.gas_limit_for_split(with_fee) == 7_500_000
    assert GAS_LIMIT_BY_FUNCTION["swapSplitV1"] == 7_400_000
    assert GAS_LIMIT_BY_FUNCTION["swapSplitWithFeeV1"] == 7_500_000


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


async def test_wait_for_split_swap_refuses_a_regular_fee_swap():
    router = _waiting_router(_receipt(_regular_fee_swap_logs()))

    with pytest.raises(InvalidInputError, match="precedes a Swapped"):
        await router.wait_for_split_swap("0xabc")


async def test_wait_for_swap_refuses_a_receipt_with_several_swapped_events():
    logs = PLAIN["call"]["logs"]
    assert len(_router_swapped_indexes(logs)) == 2
    router = _waiting_router(_receipt(logs))

    with pytest.raises(InvalidInputError, match="wait_for_split_swap"):
        await router.wait_for_swap("0xabc")


async def test_wait_for_swap_refuses_a_one_leg_fee_split():
    """[Swapped, FrontendFeeCharged] is a split's order, and its Swapped is gross.

    Only the router's logs are read, so this holds however the split was called
    (directly, or through another contract).
    """
    router = _waiting_router(_receipt(_one_leg_logs(WITH_FEE)))

    with pytest.raises(InvalidInputError, match="wait_for_split_swap"):
        await router.wait_for_swap("0xabc")


async def test_wait_for_swap_decodes_a_regular_fee_swap():
    router = _waiting_router(_receipt(_regular_fee_swap_logs()))

    result = await router.wait_for_swap("0xabc")

    first = EXPECTED_LEGS[0]
    assert (result.amount_in, result.amount_out) == (first.amount_in, first.amount_out)
    assert result.executed_venue == KALIBER
    assert result.recipient == SENDER
    assert result.fee == FeeCharged(recipient=FEE_RECIPIENT, amount=FEE_AMOUNT)


async def test_wait_for_swap_decodes_a_one_leg_split_without_a_fee():
    router = _waiting_router(_receipt(_one_leg_logs(PLAIN)))

    result = await router.wait_for_swap("0xabc")

    first = EXPECTED_LEGS[0]
    assert (result.amount_in, result.amount_out) == (first.amount_in, first.amount_out)
    assert result.executed_venue == KALIBER
    assert result.fee is None


@pytest.mark.parametrize(
    ("topic0", "event"), [(SWAPPED_TOPIC, "Swapped"), (FEE_TOPIC, "FrontendFeeCharged")]
)
async def test_wait_for_swap_refuses_a_malformed_router_event(topic0, event):
    router = _waiting_router(_receipt(_tampered(_regular_fee_swap_logs(), topic0)))

    with pytest.raises(ClientError, match=f"malformed {event} log"):
        await router.wait_for_swap("0xabc")


TX_HASH = "0x" + "ab" * 32


class ReceiptProvider:
    """Serves one receipt over JSON-RPC, as a node would; refuses every other method."""

    def __init__(self, logs: list[dict]) -> None:
        self.methods: list[str] = []
        self.logs = logs

    async def make_request(self, method: str, params: list) -> dict:
        self.methods.append(method)
        if method != "eth_getTransactionReceipt":
            return {"jsonrpc": "2.0", "id": 1, "error": {"code": -32601, "message": method}}
        block = {"blockHash": "0x" + "11" * 32, "blockNumber": hex(BLOCK_NUMBER)}
        logs = [
            {
                **log,
                **block,
                "transactionHash": TX_HASH,
                "transactionIndex": "0x0",
                "logIndex": hex(i),
                "removed": False,
            }
            for i, log in enumerate(self.logs)
        ]
        receipt = {
            **block,
            "transactionHash": TX_HASH,
            "transactionIndex": "0x0",
            "from": SENDER,
            "to": "0x" + "cd" * 20,
            "status": "0x1",
            "gasUsed": "0x1",
            "cumulativeGasUsed": "0x1",
            "effectiveGasPrice": "0x1",
            "contractAddress": None,
            "logsBloom": "0x" + "00" * 256,
            "type": "0x2",
            "logs": logs,
        }
        return {"jsonrpc": "2.0", "id": 1, "result": receipt}


def _receipt_router(logs: list[dict]) -> tuple[PropAmmRouter, ReceiptProvider]:
    router, _ = _router()
    provider = ReceiptProvider(logs)
    router.client.w3.provider.make_request = provider.make_request

    async def swap(params, opts=None):
        return TX_HASH

    router.swap = swap
    return router, provider


@pytest.mark.parametrize("call", ["wait_for_swap", "swap_and_wait"])
async def test_wait_for_swap_reads_only_the_receipt(call):
    """End to end through web3's receipt formatting: no eth_getTransactionByHash."""
    router, provider = _receipt_router(_regular_fee_swap_logs())

    if call == "wait_for_swap":
        result = await router.wait_for_swap(TX_HASH)
    else:
        result = await router.swap_and_wait(_params())

    assert result.fee == FeeCharged(recipient=FEE_RECIPIENT, amount=FEE_AMOUNT)
    assert result.amount_out == EXPECTED_LEGS[0].amount_out
    assert set(provider.methods) == {"eth_getTransactionReceipt"}


async def test_wait_for_swap_refuses_a_split_from_the_receipt_alone():
    router, provider = _receipt_router(_one_leg_logs(WITH_FEE))

    with pytest.raises(InvalidInputError, match="wait_for_split_swap"):
        await router.wait_for_swap(TX_HASH)
    assert set(provider.methods) == {"eth_getTransactionReceipt"}
