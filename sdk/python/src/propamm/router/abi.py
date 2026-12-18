"""Router ABI, loaded from the contract's own compiled artifact.

``propamm_router_abi.json`` is ``forge inspect PropAMMRouter abi`` minus the
proxy initializers (``initialize``, ``initializeV<n>``): they run only as part of
a deploy or upgrade, never through the SDK. web3.py handles the encoding/decoding
for us — calldata and return values. It doesn't name a custom error: a reverted
call surfaces only the raw 4-byte selector (web3 never maps it back to a
signature, in any path). :func:`name_error` covers that, decoding the selector
against the ABI's error entries. Events go through :func:`decode_event`, which
takes raw topics and data, so mined receipts and ``eth_simulateV1`` logs (plain
JSON, outside web3's receipt formatting) share one decoder. Both are built on
``web3.utils`` helpers plus ``eth-abi``.
"""

from __future__ import annotations

import json
from functools import lru_cache
from importlib.resources import files
from typing import Any

from eth_abi import decode as abi_decode
from eth_abi import encode as abi_encode
from web3.utils import (
    event_abi_to_log_topic,
    filter_abi_by_type,
    function_abi_to_4byte_selector,
    get_abi_input_types,
)

#: The router's ABI (the compiled contract's own ABI, without the initializers).
ROUTER_ABI = json.loads((files(__package__) / "propamm_router_abi.json").read_text())

#: Minimal ERC-20 ABI for router approvals (not part of the router's ABI).
ERC20_ABI = [
    {
        "type": "function",
        "name": "approve",
        "stateMutability": "nonpayable",
        "inputs": [
            {"name": "spender", "type": "address"},
            {"name": "amount", "type": "uint256"},
        ],
        "outputs": [{"name": "", "type": "bool"}],
    },
    {
        "type": "function",
        "name": "allowance",
        "stateMutability": "view",
        "inputs": [
            {"name": "owner", "type": "address"},
            {"name": "spender", "type": "address"},
        ],
        "outputs": [{"name": "", "type": "uint256"}],
    },
]


@lru_cache(maxsize=1)
def _error_table() -> dict[bytes, dict]:
    """selector -> error ABI, for every custom error in ``ROUTER_ABI``."""
    return {
        function_abi_to_4byte_selector(entry): entry
        for entry in filter_abi_by_type("error", ROUTER_ABI)
    }


@lru_cache(maxsize=None)
def _event_entry(name: str) -> tuple[bytes, dict]:
    """(topic0, event ABI) for the router event ``name``."""
    for entry in filter_abi_by_type("event", ROUTER_ABI):
        if entry["name"] == name:
            return event_abi_to_log_topic(entry), entry
    raise KeyError(f"router ABI has no event {name}")


def decode_event(name: str, topics: list[bytes], data: bytes) -> dict[str, Any] | None:
    """Decode one log as the router event ``name``: its arguments by name.

    ``None`` when the log is a different event (its topic0 doesn't match).
    Otherwise the log must be exactly the ABI encoding of the event: a wrong
    topic count, or data that doesn't re-encode to the same bytes (such as a
    trailing word), raises ``ValueError``; data or topics that don't decode at
    all (short, or with dirty padding) raise ``eth_abi``'s ``DecodingError``.
    Addresses decode as lowercase hex strings.
    """
    topic0, entry = _event_entry(name)
    if not topics or bytes(topics[0]) != topic0:
        return None
    indexed = [arg for arg in entry["inputs"] if arg["indexed"]]
    unindexed = [arg for arg in entry["inputs"] if not arg["indexed"]]
    if len(topics) != 1 + len(indexed):
        raise ValueError(f"{name} log has {len(topics)} topics, expected {1 + len(indexed)}")
    args = {
        arg["name"]: abi_decode([arg["type"]], bytes(topic))[0]
        for arg, topic in zip(indexed, topics[1:])
    }
    types = [arg["type"] for arg in unindexed]
    values = abi_decode(types, bytes(data))
    expected = abi_encode(types, values)
    if expected != bytes(data):
        raise ValueError(
            f"{name} log data is {len(data)} bytes, not the {len(expected)}-byte encoding "
            "of its arguments"
        )
    args.update(zip((arg["name"] for arg in unindexed), values))
    return args


def name_error(data: bytes) -> str | None:
    """Name a raw revert payload against the router's custom errors.

    E.g. ``InsufficientOutput(1000, 900)``. ``None`` when the selector is
    unknown or the payload is too short.
    """
    data = bytes(data)
    if len(data) < 4:
        return None
    entry = _error_table().get(data[:4])
    if entry is None:
        return None
    types = get_abi_input_types(entry)
    if not types:
        return f"{entry['name']}()"
    values = abi_decode(types, data[4:])
    return f"{entry['name']}({', '.join(str(value) for value in values)})"
