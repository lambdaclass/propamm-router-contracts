"""Thin wrapper around ``AsyncWeb3`` for reading from and writing to contracts.

web3.py does the heavy lifting — contract calls, ABI encode/decode, event
decoding, transaction building/signing. The one thing it doesn't expose is
``eth_call`` with a *block* override (the 4th RPC parameter), which on-chain
quotes need so venues see a matching block context; :meth:`call_with_overrides`
fills that gap with a raw request and re-shapes reverts into :class:`RevertError`.
"""

from __future__ import annotations

from dataclasses import dataclass
from typing import Any

from eth_account.signers.local import LocalAccount
from eth_typing import ChecksumAddress
from eth_utils import to_checksum_address
from web3 import AsyncWeb3
from web3.contract import AsyncContract
from web3.contract.async_contract import AsyncContractFunction
from web3.exceptions import ContractLogicError, Web3Exception

from ._tls import ssl_context
from .common.accounts import account_from_key
from .error import ClientError, RevertError

#: How long ``wait_for_transaction`` polls before giving up, in seconds.
RECEIPT_TIMEOUT_SECONDS = 120

#: Hardcoded gas limit per on-chain function. :meth:`ContractClient.send`
#: attaches this value directly, skipping gas estimation — estimation
#: under-shoots when execution takes a heavier branch than it simulated (e.g. a
#: cheap venue fill estimated, but the ~2x-costlier Uniswap fallback executed).
#:
#: Keyed by on-chain function name; the tiers reflect how much quoting each
#: entrypoint does (none -> all venues). Functions absent here are sent without an
#: explicit limit, so web3 estimates them as usual.
#:
#: Values are a worst-case bound plus 15% headroom, measured against the live
#: 12-venue whitelist with Titan's pAMM state: every venue's costliest quote (the
#: all-venue tiers), plus the costliest execution path (a venue under-fills, then
#: the Uniswap fallback runs), plus the fee skim, scaled for 63/64 gas forwarding.
#: Metric dominates (~1.1M gas per quote, ~1.3M per swap). Every venue added to
#: the whitelist adds its quote cost to the all-venue tiers.
#:
#: The split entries (``swapSplitV1``, ``swapSplitWithFeeV1``) cannot be bounded
#: that way: split planning gas grows with the order size and the whitelist, so
#: no fixed limit covers every order. They are the most gas a split needed in
#: repeated USDC<->WETH runs against the live 14-venue whitelist with Titan's
#: pAMM state (~6.3M, a $1M order), scaled for 63/64 forwarding, plus 15%
#: headroom. Larger orders need more ($2.5M took 7.7M-23.2M, median 10.4M), and
#: EIP-7825 caps any transaction at 16,777,216 gas, so a split above that cannot
#: execute at all: size the order down or use ``swapV1``.
GAS_LIMIT_BY_FUNCTION: dict[str, int] = {
    "swapV1": 4_500_000,
    "swapWithFeeV1": 4_700_000,
    "swapViaSelectedVenuesV1": 4_500_000,
    "swapViaSelectedVenuesWithFeeV1": 4_700_000,
    "swapViaVenueV1": 2_100_000,
    "swapViaVenueWithFeeV1": 2_200_000,
    "swapSplitV1": 7_400_000,
    "swapSplitWithFeeV1": 7_500_000,
}

#: JSON-RPC "method not found": the node does not implement the method.
_METHOD_NOT_FOUND = -32601


@dataclass
class SimulatedCall:
    """One call's outcome from :meth:`ContractClient.simulate`."""

    success: bool
    #: The call's return data (empty when it reverted; see ``revert``).
    return_data: bytes
    gas_used: int
    #: The call's logs as the node returned them (``address``/``topics``/``data``
    #: as hex strings), in emission order.
    logs: list[dict[str, Any]]
    #: Set when the call reverted, carrying the node's message and revert payload.
    revert: RevertError | None = None


@dataclass
class SimulatedBlock:
    """The block :meth:`ContractClient.simulate` ran, as the node reports it."""

    #: The simulated block's number.
    number: int
    #: The simulated block's timestamp, in seconds.
    timestamp: int
    #: One result per call sent, in order.
    calls: list[SimulatedCall]


class ContractClient:
    """JSON-RPC contract client.

    Construct read-only with ``ContractClient(rpc_url)`` (quotes and views
    work; sends don't) or signing with ``ContractClient(rpc_url, account=...)``
    / :meth:`connect_with_signer`.
    """

    def __init__(self, rpc_url: str, account: LocalAccount | None = None) -> None:
        # Verify TLS against certifi's CA bundle rather than the (sometimes empty)
        # system store, so an https RPC works regardless of how Python was installed.
        request_kwargs = {"ssl": ssl_context()} if rpc_url.startswith("https") else {}
        self.w3 = AsyncWeb3(AsyncWeb3.AsyncHTTPProvider(rpc_url, request_kwargs=request_kwargs))
        self.account = account

    @classmethod
    def connect(cls, rpc_url: str) -> ContractClient:
        """Read-only client."""
        return cls(rpc_url)

    @classmethod
    def connect_with_signer(cls, rpc_url: str, private_key: str) -> ContractClient:
        """Signing client from a 0x-prefixed (or bare) private key."""
        return cls(rpc_url, account_from_key(private_key))

    @property
    def signer_address(self) -> ChecksumAddress | None:
        """Address of the configured signer, if any."""
        return self.account.address if self.account else None

    def contract(self, address: str, abi: list) -> AsyncContract:
        """A web3 contract bound to ``address`` and ``abi``."""
        return self.w3.eth.contract(address=to_checksum_address(address), abi=abi)

    async def call_with_overrides(
        self,
        function: AsyncContractFunction,
        *,
        state_override: dict[str, Any] | None = None,
        block_number: int | None = None,
        block_timestamp: int | None = None,
    ) -> bytes:
        """``eth_call`` a function with state and/or block overrides; return raw data.

        web3's ``ContractFunction.call`` supports state overrides but not block
        overrides, so this issues the raw request. The caller decodes the
        result with the function's ABI.
        """
        tx: dict[str, Any] = {
            "to": function.address,
            "data": function._encode_transaction_data(),
        }
        if self.signer_address is not None:
            tx["from"] = self.signer_address

        params: list[Any] = [tx, "latest"]
        block_overrides = _block_overrides(block_number, block_timestamp)
        if block_overrides:
            params.extend([state_override or {}, block_overrides])
        elif state_override:
            params.append(state_override)

        response = await self.w3.provider.make_request("eth_call", params)
        if response.get("error"):
            raise _revert_from_rpc_error(response["error"])
        result = response.get("result")
        if result is None:
            raise ClientError("eth_call returned no result")
        return bytes(self.w3.to_bytes(hexstr=result))

    async def simulate(
        self,
        calls: list[tuple[AsyncContractFunction, int]],
        *,
        sender: str,
        state_override: dict[str, Any] | None = None,
        block_number: int | None = None,
        block_timestamp: int | None = None,
    ) -> SimulatedBlock:
        """``eth_simulateV1`` a sequence of calls in one simulated block.

        Each entry is ``(function, value_wei)``, sent from ``sender`` in order,
        each seeing the previous calls' state changes. State and block overrides
        apply to the simulated block, like :meth:`call_with_overrides`. Runs with
        ``validation: false`` (no nonce, fee or base-fee checks), but balances are
        real: ``sender`` must hold whatever the calls spend.

        The simulated block builds on ``latest``, or on block
        ``block_number - 1`` when ``block_number`` is overridden: the simulated
        number must exceed the base block's, so ``latest`` fails once the node
        has imported that block. A node that lacks the parent block errors.

        Raises :class:`ClientError` when the node does not implement
        ``eth_simulateV1``, rejects the request, or reports a block number or
        timestamp other than the overridden one. A reverted call is not an
        exception here: it comes back with ``success=False`` and ``revert`` set.
        """
        simulated: list[dict[str, Any]] = []
        for function, value in calls:
            call: dict[str, Any] = {
                "from": sender,
                "to": function.address,
                "data": function._encode_transaction_data(),
            }
            if value:
                call["value"] = hex(value)
            simulated.append(call)

        block: dict[str, Any] = {"calls": simulated}
        block_overrides = _block_overrides(block_number, block_timestamp)
        if block_overrides:
            block["blockOverrides"] = block_overrides
        if state_override:
            block["stateOverrides"] = state_override
        payload = {"blockStateCalls": [block], "validation": False}

        base = hex(block_number - 1) if block_number is not None else "latest"
        response = await self.w3.provider.make_request("eth_simulateV1", [payload, base])
        error = response.get("error")
        if error:
            if isinstance(error, dict) and error.get("code") == _METHOD_NOT_FOUND:
                raise ClientError(
                    "this RPC does not support eth_simulateV1, which quote_split needs"
                )
            message = error.get("message", error) if isinstance(error, dict) else error
            raise ClientError(f"eth_simulateV1 failed: {message}")

        result = response.get("result")
        if not isinstance(result, list) or len(result) != 1 or not isinstance(result[0], dict):
            raise ClientError("eth_simulateV1 did not return exactly one simulated block")
        header = {}
        for field in ("number", "timestamp"):
            try:
                header[field] = int(result[0][field], 16)
            except (KeyError, TypeError, ValueError) as exc:
                raise ClientError(
                    f"eth_simulateV1 returned a block without a valid {field}"
                ) from exc
        for field, wanted in (("number", block_number), ("timestamp", block_timestamp)):
            if wanted is not None and header[field] != wanted:
                raise ClientError(
                    f"eth_simulateV1 simulated block {field} {header[field]}, "
                    f"not the requested {wanted}"
                )
        results = result[0].get("calls")
        if not isinstance(results, list) or len(results) != len(simulated):
            got = len(results) if isinstance(results, list) else "no"
            raise ClientError(
                f"eth_simulateV1 returned {got} call results for {len(simulated)} calls"
            )
        return SimulatedBlock(
            header["number"], header["timestamp"], [_parse_simulated_call(raw) for raw in results]
        )

    async def send(
        self,
        function: AsyncContractFunction,
        value: int | None = None,
        gas_limit: int | None = None,
    ) -> str:
        """Build, sign, and send ``function`` as a transaction. Returns the tx hash.

        web3 fills nonce, gas, fees, and chain id via ``build_transaction``.

        Gas limit precedence: an explicit ``gas_limit``, else the per-function
        default (:data:`GAS_LIMIT_BY_FUNCTION`), else web3's estimation. Setting a
        limit skips estimation, which can under-shoot the executed branch.
        """
        if self.account is None:
            raise ClientError("ContractClient was created without a signer; sends are unavailable")
        try:
            # web3 fills gas, fees, and chain id in `build_transaction`, but not the
            # nonce — supply it ourselves (pending, so back-to-back sends don't collide).
            nonce = await self.w3.eth.get_transaction_count(self.account.address, "pending")
            tx_params: dict[str, Any] = {
                "from": self.account.address,
                "value": value or 0,
                "nonce": nonce,
            }
            # Setting `gas` makes web3 skip its eth_estimateGas call.
            limit = (
                gas_limit if gas_limit is not None else GAS_LIMIT_BY_FUNCTION.get(function.fn_name)
            )
            if limit is not None:
                tx_params["gas"] = limit
            tx = await function.build_transaction(tx_params)
            signed = self.account.sign_transaction(tx)
            raw = getattr(signed, "raw_transaction", None) or signed.rawTransaction
            return self.w3.to_hex(await self.w3.eth.send_raw_transaction(raw))
        except ContractLogicError as exc:
            # A revert surfaced during gas estimation (e.g. slippage, deadline).
            # web3 has no ABI context here, so it carries only the raw revert
            # payload — pass it through on `data` so the router can name it.
            raise RevertError(_web3_message(exc), _revert_data(exc)) from exc
        except Web3Exception as exc:
            # Insufficient funds, bad nonce, transport failure, ... — keep the
            # SDK's exception surface consistent (see ClientError's docstring).
            raise ClientError(_web3_message(exc)) from exc

    async def wait_for_transaction(self, tx_hash: str) -> Any:
        """Wait until a transaction is mined and return its receipt."""
        return await self.w3.eth.wait_for_transaction_receipt(
            tx_hash, timeout=RECEIPT_TIMEOUT_SECONDS
        )


def _block_overrides(block_number: int | None, block_timestamp: int | None) -> dict[str, str]:
    """The ``{number, time}`` block override, keeping only the fields that are set."""
    overrides: dict[str, str] = {}
    if block_number is not None:
        overrides["number"] = hex(block_number)
    if block_timestamp is not None:
        overrides["time"] = hex(block_timestamp)
    return overrides


def _parse_simulated_call(raw: Any) -> SimulatedCall:
    """Parse one ``eth_simulateV1`` call result, rejecting anything malformed."""
    if not isinstance(raw, dict):
        raise ClientError(f"eth_simulateV1 returned a malformed call result: {raw!r}")
    try:
        status = int(raw["status"], 16)
        return_data = bytes.fromhex(_strip_0x(raw["returnData"]))
        gas_used = int(raw["gasUsed"], 16)
    except (AttributeError, KeyError, TypeError, ValueError) as exc:
        raise ClientError(f"eth_simulateV1 returned a malformed call result: {raw!r}") from exc
    logs = raw.get("logs")
    if not isinstance(logs, list):
        raise ClientError(f"eth_simulateV1 call result has no logs list: {raw!r}")
    if status not in (0, 1):
        raise ClientError(f"eth_simulateV1 returned an unknown call status {raw['status']}")

    revert: RevertError | None = None
    if status == 0:
        error = raw.get("error")
        revert = (
            _revert_from_rpc_error(error)
            if isinstance(error, dict)
            else RevertError("execution reverted")
        )
        if revert.data is None and return_data:
            revert = RevertError(revert.message, return_data)
    return SimulatedCall(
        success=status == 1,
        return_data=return_data,
        gas_used=gas_used,
        logs=logs,
        revert=revert,
    )


def _strip_0x(value: str) -> str:
    return value[2:] if value.startswith(("0x", "0X")) else value


def _revert_data(exc: ContractLogicError) -> bytes | None:
    """The raw revert payload off a web3 contract error, as bytes (or ``None``)."""
    raw = getattr(exc, "data", None)
    if isinstance(raw, (bytes, bytearray)):
        return bytes(raw)
    if isinstance(raw, str) and raw.startswith("0x") and len(raw) > 2:
        try:
            return bytes.fromhex(raw[2:])
        except ValueError:
            return None
    return None


def _web3_message(exc: Web3Exception) -> str:
    """Extract a clean message from a web3 exception.

    web3 stores ``(message, data)`` in ``args`` (so ``str(exc)`` is an ugly
    tuple), and ``Web3RPCError.message`` is the raw JSON-RPC error object —
    prefer ``.message``, unwrapping the nested ``message`` when it's a dict.
    """
    message = getattr(exc, "message", None)
    if isinstance(message, dict):
        return message.get("message") or str(message)
    return message or str(exc)


def _revert_from_rpc_error(error: dict[str, Any]) -> RevertError:
    """Re-shape a JSON-RPC ``error`` object into a :class:`RevertError`.

    The revert payload arrives in ``error.data`` (a hex string, sometimes
    nested) on reverts; recover it so the router can name the custom error.
    """
    message = error.get("message", "execution reverted")
    raw = error.get("data")
    if isinstance(raw, dict):
        raw = raw.get("data") or raw.get("result")
    data: bytes | None = None
    if isinstance(raw, str) and raw.startswith("0x") and len(raw) > 2:
        try:
            data = bytes.fromhex(raw[2:])
        except ValueError:
            data = None
    return RevertError(message, data)
