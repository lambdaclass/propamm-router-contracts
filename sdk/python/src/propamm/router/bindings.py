"""``PropAMMRouter`` bindings, built on a web3 contract object.

web3 encodes calldata, decodes return values and events, and builds/signs
transactions. Method names drop the on-chain ``V1`` suffix: ``router.swap(...)``
calls ``swapV1``, and so on.
"""

from __future__ import annotations

import asyncio
import time
from dataclasses import dataclass
from typing import Any

from eth_abi import decode as abi_decode
from eth_abi.exceptions import DecodingError
from eth_typing import ChecksumAddress
from eth_utils import to_checksum_address
from web3.constants import ADDRESS_ZERO

from ..client import GAS_LIMIT_BY_FUNCTION, ContractClient, SimulatedCall
from ..common.helpers import BPS_DENOMINATOR, parse_address
from ..common.tokens import ETH_SENTINEL
from ..error import (
    ClientError,
    InvalidInputError,
    MissingEventError,
    RevertError,
    TransactionRevertedError,
)
from ..overrides import (
    BEACON_GENESIS_TS,
    SECS_PER_SLOT,
    OverridesSnapshot,
    OverridesSource,
    OverridesWsSource,
    to_state_override,
)
from .abi import ERC20_ABI, ROUTER_ABI, decode_event, name_error

#: Maximum frontend fee accepted by the router, in bps.
MAX_FEE_BPS = 100

# Sentinel for "use the router's attached overrides source" (the default).
_ATTACHED = object()


@dataclass
class FrontendFee:
    """Frontend fee skimmed from a swap's output — pass via ``SwapOptions.frontend_fee``."""

    bps: int
    recipient: str


@dataclass
class SwapParams:
    """Common parameters shared by every swap entrypoint."""

    #: Token being sold, or ``ETH_SENTINEL`` for native ETH.
    token_in: str
    #: Token being bought, or ``ETH_SENTINEL`` for native ETH.
    token_out: str
    #: Exact amount of ``token_in`` to sell, in atomic units.
    amount_in: int
    #: Minimum acceptable amount of ``token_out`` (net of the frontend fee, when one is passed).
    amount_out_min: int
    #: Address that receives ``token_out``.
    recipient: str
    #: Unix timestamp after which the swap is no longer valid (see ``deadline_in``).
    deadline: int

    def _values(self) -> list:
        return [
            self.token_in,
            self.token_out,
            self.amount_in,
            self.amount_out_min,
            self.recipient,
            self.deadline,
        ]


@dataclass
class Quote:
    """Result of an on-chain quote: best output and the venue that produced it."""

    amount_out: int
    venue: ChecksumAddress


@dataclass
class FeeCharged:
    """Frontend fee actually charged by a swap."""

    recipient: ChecksumAddress
    amount: int


@dataclass
class SwapResult:
    """Decoded outcome of a mined swap (from the ``Swapped`` event)."""

    hash: str
    receipt: Any
    amount_in: int
    amount_out: int
    #: The venue that filled, or the Uniswap fallback router address.
    executed_venue: ChecksumAddress
    recipient: ChecksumAddress
    #: Present when the swap charged a frontend fee (``FrontendFeeCharged``).
    fee: FeeCharged | None = None


@dataclass
class QuoteOptions:
    """Per-call quote options; defaults mirror the plain :meth:`PropAmmRouter.quote`."""

    #: Override source for this call: the default uses the router's attached
    #: source; ``None`` quotes without overrides; an ``OverridesSource`` or a
    #: fixed ``OverridesSnapshot`` overrides just this call.
    overrides: Any = _ATTACHED
    #: Inject the Bebop default slot when no Bebop entry is present.
    bebop_default: bool = True
    #: Restrict the quote to these venues: a single entry quotes that venue
    #: directly, several pick the best among them. Must be non-empty when
    #: present; ``None`` quotes across every whitelisted venue.
    venues: list[str] | None = None


@dataclass
class SwapOptions:
    """Per-swap options; defaults mirror the plain :meth:`PropAmmRouter.swap`."""

    #: Restrict the swap to these venues (same semantics as ``QuoteOptions.venues``).
    venues: list[str] | None = None
    #: Optional frontend fee skimmed from the output; routes through the
    #: contract's ``WithFee`` selector (validated before sending).
    frontend_fee: FrontendFee | None = None
    #: Explicit gas limit (gas units) for the transaction. Overrides the
    #: hardcoded per-function default.
    gas_limit: int | None = None


@dataclass
class SplitSwapOptions:
    """Per-swap options for :meth:`PropAmmRouter.swap_split`.

    There is no ``venues`` field: a split always plans over the whole whitelist.
    """

    #: Optional frontend fee skimmed from the output; routes through
    #: ``swapSplitWithFeeV1`` (validated before sending).
    frontend_fee: FrontendFee | None = None
    #: Explicit gas limit (gas units) for the transaction. Overrides the
    #: hardcoded per-function default.
    gas_limit: int | None = None


@dataclass
class SplitLeg:
    """One executed leg of a split swap, from its router ``Swapped`` event."""

    #: The propAMM venue that filled the leg, or the Uniswap fallback router
    #: for the remainder leg.
    venue: ChecksumAddress
    #: Input routed through this leg.
    amount_in: int
    #: Output of this leg, gross of any frontend fee.
    amount_out: int


@dataclass
class SplitSwapResult:
    """Decoded outcome of a mined split swap (one ``Swapped`` event per leg)."""

    hash: str
    receipt: Any
    #: Sum of the legs' inputs.
    amount_in: int
    #: Output delivered to the recipient: the legs' gross output minus the fee.
    amount_out: int
    #: Executed legs in execution order; the Uniswap remainder, if any, is last.
    legs: list[SplitLeg]
    recipient: ChecksumAddress
    #: Present when the swap charged a frontend fee (``FrontendFeeCharged``).
    fee: FeeCharged | None = None


@dataclass
class SplitQuoteOptions:
    """Per-call options for :meth:`PropAmmRouter.quote_split`."""

    #: Override source for this call, with the same semantics as
    #: ``QuoteOptions.overrides``.
    overrides: Any = _ATTACHED
    #: Inject the Bebop default slot when no Bebop entry is present.
    bebop_default: bool = True
    #: Address the swap is simulated from; it must hold ``amount_in`` of
    #: ``token_in``. Defaults to the client's signer.
    account: str | None = None
    #: Simulate ``swapSplitWithFeeV1`` with this fee (validated first).
    frontend_fee: FrontendFee | None = None


@dataclass
class SplitQuote:
    """Result of a simulated split swap (:meth:`PropAmmRouter.quote_split`)."""

    #: Output the recipient would receive; net of the fee when one is set.
    amount_out: int
    #: The legs the simulation executed, in execution order.
    legs: list[SplitLeg]
    #: Gas used by the simulated swap call.
    gas_used: int
    #: The overridden block number, when overrides applied.
    block_number: int | None = None


# Quote function name per venue-restriction mode.
_QUOTE_FUNCS = {
    "all": "quoteV1",
    "single": "quoteVenueV1",
    "selected": "quoteSelectedVenuesV1",
}

# Swap function names (plain / frontend-fee) per venue-restriction mode.
_SWAP_FUNCS = {
    "all": ("swapV1", "swapWithFeeV1"),
    "single": ("swapViaVenueV1", "swapViaVenueWithFeeV1"),
    "selected": ("swapViaSelectedVenuesV1", "swapViaSelectedVenuesWithFeeV1"),
}

# Split swap function names (plain / frontend-fee).
_SPLIT_FUNCS = ("swapSplitV1", "swapSplitWithFeeV1")

# Router events that describe a swap's outcome.
_SWAP_EVENTS = ("Swapped", "FrontendFeeCharged")

# Seconds past the simulated block time that `quote_split` sets as the deadline.
_SPLIT_QUOTE_DEADLINE_SECS = 3600


class PropAmmRouter:
    """Typed ``PropAMMRouter`` bindings.

    Quotes apply pAMM state overrides from the attached source by default (a
    streaming :class:`OverridesWsSource` unless one is provided).
    """

    def __init__(
        self,
        client: ContractClient,
        address: str,
        overrides: OverridesSource | None = None,
    ) -> None:
        self.client = client
        self.address = to_checksum_address(address)
        self.overrides: OverridesSource = overrides or OverridesWsSource()
        self._contract = client.contract(self.address, ROUTER_ABI)

    # ------ Quotes ------
    # The quote functions are nonpayable on-chain, so they go through
    # `eth_call` simulation. By default the simulation carries the latest pAMM
    # state overrides (plus their block number/timestamp) so venues quote fresh
    # off-chain liquidity — and that block override is the one thing web3's
    # `.call()` can't do, so override-carrying quotes go through the raw path.

    async def quote(
        self,
        token_in: str,
        token_out: str,
        amount_in: int,
        opts: QuoteOptions | None = None,
    ) -> Quote:
        """Best quote across all whitelisted venues and the Uniswap V3 fallback.

        ``opts.venues`` restricts the quote; restricted quotes fall back to the
        Uniswap V3 quote (reporting the fallback router as ``venue``) when no
        listed venue can be priced.
        """
        opts = opts or QuoteOptions()
        mode, venue_args = _venue_dispatch(opts.venues)
        function = getattr(self._contract.functions, _QUOTE_FUNCS[mode])(
            *venue_args, token_in, token_out, amount_in
        )
        # One path: `call_with_overrides` runs a plain eth_call when no overrides
        # apply, so quote reverts always decode into named errors via _named_revert.
        overrides = await self._resolve_overrides(opts)
        try:
            raw = await self.client.call_with_overrides(function, **(overrides or {}))
        except RevertError as error:
            raise _named_revert(error) from error
        amount_out, venue = abi_decode(["uint256", "address"], raw)
        return Quote(amount_out=amount_out, venue=to_checksum_address(venue))

    async def get_quotes(
        self,
        token_in: str,
        token_out: str,
        amount_in: int,
        opts: QuoteOptions | None = None,
    ) -> list[Quote]:
        """Every venue that actually prices this pair, best output first.

        Each venue is quoted on its own through ``quoteVenueV1``, which
        propagates the venue's revert. Quoting them together would go through
        ``quoteSelectedVenuesV1``, which falls back to Uniswap and would report
        every venue as alive. Venues that revert or quote zero are dropped, so
        the result doubles as the venue list for ``swapViaSelectedVenuesV1``.

        ``opts.venues`` narrows the candidates; by default every whitelisted
        venue is tried. All of them price against one snapshot, so the outputs
        are comparable — resolving overrides per venue would mix blocks.
        """
        opts = opts or QuoteOptions()
        venues = opts.venues or await self.get_whitelisted_venues()
        snapshot = await self._resolve_snapshot(opts)

        async def one(venue: str) -> Quote | None:
            per_venue = QuoteOptions(
                overrides=snapshot, bebop_default=opts.bebop_default, venues=[venue]
            )
            try:
                return await self.quote(token_in, token_out, amount_in, per_venue)
            # Only a revert means "this venue does not price the pair". Anything
            # else (transport, node) must surface instead of silently shortening
            # the list.
            except RevertError:
                return None

        quotes = await asyncio.gather(*(one(venue) for venue in venues))
        return sorted(
            (quote for quote in quotes if quote is not None and quote.amount_out > 0),
            key=lambda quote: quote.amount_out,
            reverse=True,
        )

    async def quote_split(
        self,
        token_in: str,
        token_out: str,
        amount_in: int,
        opts: SplitQuoteOptions | None = None,
    ) -> SplitQuote:
        """Quote a split swap by simulating it with ``eth_simulateV1``.

        The router has no on-chain split quote, so this simulates the real swap
        (``swapSplitV1``, or ``swapSplitWithFeeV1`` with ``opts.frontend_fee``)
        from ``opts.account`` in one block, carrying the same state and block
        overrides as :meth:`quote`. ERC-20 input is approved first (to zero,
        then ``amount_in``) inside the simulation; the account must hold
        ``amount_in`` of ``token_in``. The swap uses ``amount_out_min = 0`` and
        delivers to the account.

        ``amount_out`` is the swap's return value: what the recipient receives,
        net of the fee. Every simulated call must succeed, and the result must
        be the requested trade (sender, tokens, recipient, total input, fee and
        block), else this raises.

        The quote is one block's plan: the router re-plans the split when the
        swap executes, so the legs can differ, and ``amount_out_min`` is the
        only protection. Raises the router's named :class:`RevertError` when
        the simulated swap reverts, a :class:`RevertError` naming the step when
        an approval fails, and :class:`ClientError` when the RPC lacks
        ``eth_simulateV1`` or the simulation does not match the request.
        """
        opts = opts or SplitQuoteOptions()
        account = opts.account if opts.account is not None else self.client.signer_address
        if account is None:
            raise InvalidInputError(
                "quote_split simulates from an account: set SplitQuoteOptions.account "
                "or use a client with a signer"
            )
        account = parse_address(account)

        overrides = await self._resolve_overrides(
            QuoteOptions(overrides=opts.overrides, bebop_default=opts.bebop_default)
        )
        block_time = overrides.get("block_timestamp") if overrides else None
        now = block_time if block_time is not None else int(time.time())
        params = SwapParams(
            token_in=token_in,
            token_out=token_out,
            amount_in=amount_in,
            amount_out_min=0,
            recipient=account,
            deadline=now + _SPLIT_QUOTE_DEADLINE_SECS,
        )
        swap = self._split_function(params, opts.frontend_fee)

        if _eq(token_in, ETH_SENTINEL):
            approvals = []
            calls = [(swap, amount_in)]
        else:
            # USDT-style tokens reject a non-zero -> non-zero approve, so reset first.
            erc20 = self.client.contract(token_in, ERC20_ABI)
            approvals = [
                f"{token_in}.approve(router, 0)",
                f"{token_in}.approve(router, {amount_in})",
            ]
            calls = [
                (erc20.functions.approve(self.address, 0), 0),
                (erc20.functions.approve(self.address, amount_in), 0),
                (swap, 0),
            ]

        block = await self.client.simulate(calls, sender=account, **(overrides or {}))
        for step, call in zip(approvals, block.calls):
            _require_approved(step, call)
        result = block.calls[-1]
        if not result.success:
            raise _named_revert(result.revert or RevertError("execution reverted"))
        if len(result.return_data) != 32:
            raise ClientError(
                f"simulated {swap.fn_name} returned {len(result.return_data)} bytes, expected 32"
            )
        (amount_out,) = abi_decode(["uint256"], result.return_data)

        try:
            legs, shared, fee_event = self._split_outcome(result.logs)
        except InvalidInputError as exc:
            raise ClientError(f"simulated {swap.fn_name} is not one split: {exc}") from exc
        if shared is None:
            raise ClientError(f"simulated {swap.fn_name} emitted no router Swapped event")
        simulated = (shared["sender"], shared["tokenIn"], shared["tokenOut"], shared["recipient"])
        requested = (account, token_in, token_out, account)
        if not all(_eq(got, want) for got, want in zip(simulated, requested)):
            raise ClientError(
                "simulated split is not the requested trade: its legs report "
                f"(sender, token_in, token_out, recipient) = {simulated}, expected {requested}"
            )
        legs_in = sum(leg.amount_in for leg in legs)
        if legs_in != amount_in:
            raise ClientError(f"simulated split legs sell {legs_in}, but {amount_in} was requested")
        gross = sum(leg.amount_out for leg in legs)
        wanted_fee = opts.frontend_fee
        due = gross * wanted_fee.bps // BPS_DENOMINATOR if wanted_fee else 0
        # The router emits FrontendFeeCharged only when the floored fee is non-zero.
        expected_fee = (
            (parse_address(wanted_fee.recipient).lower(), token_out.lower(), account.lower(), due)
            if due
            else None
        )
        charged = (
            (
                fee_event["feeRecipient"].lower(),
                fee_event["tokenOut"].lower(),
                fee_event["payer"].lower(),
                fee_event["feeAmount"],
            )
            if fee_event is not None
            else None
        )
        if charged != expected_fee:
            raise ClientError(
                "simulated split's FrontendFeeCharged (recipient, token, payer, amount) is "
                f"{charged}, expected {expected_fee} for fee {wanted_fee} on {gross}"
            )
        net = gross - due
        # Only an ERC-20 output with a fee returns the recipient's measured balance change.
        exact = wanted_fee is None or _eq(token_out, ETH_SENTINEL)
        if amount_out > net or (exact and amount_out != net):
            relation = "more than" if amount_out > net else "less than"
            raise ClientError(
                f"simulated {swap.fn_name} returned {amount_out}, {relation} its legs net ({net})"
            )

        requested_block = overrides.get("block_number") if overrides else None
        return SplitQuote(
            amount_out=amount_out,
            legs=legs,
            gas_used=result.gas_used,
            block_number=block.number if requested_block is not None else None,
        )

    # ------ Swaps ------
    # ETH input: when `token_in` is `ETH_SENTINEL` the router expects
    # `msg.value == amount_in`; the bindings attach it automatically. ERC-20
    # input requires a prior allowance for the router (see `approve`).

    async def swap(self, params: SwapParams, opts: SwapOptions | None = None) -> str:
        """Swap through the best-quoting venue, or through ``opts.venues`` only.

        ``opts.frontend_fee`` routes the call through the contract's ``WithFee``
        selector, which skims the fee from the output.
        """
        opts = opts or SwapOptions()
        mode, venue_args = _venue_dispatch(opts.venues)
        args = [*venue_args, *params._values()]

        fee = opts.frontend_fee
        if fee is not None:
            _validate_fee(fee)
            # The `WithFee` selectors take the same tuple plus the fee struct last.
            args.append((fee.bps, parse_address(fee.recipient)))

        plain, with_fee = _SWAP_FUNCS[mode]
        function = getattr(self._contract.functions, with_fee if fee else plain)(*args)
        # Native-ETH input is signalled by the sentinel and paid via msg.value.
        value = params.amount_in if _eq(params.token_in, ETH_SENTINEL) else None
        return await self._send(function, value, opts.gas_limit)

    async def swap_and_wait(
        self, params: SwapParams, opts: SwapOptions | None = None
    ) -> SwapResult:
        """Same as :meth:`swap`, but waits for the receipt and decodes the result."""
        return await self.wait_for_swap(await self.swap(params, opts))

    async def wait_for_swap(self, tx_hash: str) -> SwapResult:
        """Wait until a swap is mined and decode its outcome from the router's events.

        Decodes ``Swapped`` (and, when present, ``FrontendFeeCharged``). Raises
        if the transaction reverted or emitted no ``Swapped`` event, and
        :class:`InvalidInputError`, pointing to :meth:`wait_for_split_swap`, for
        receipts that are not one regular swap: several router ``Swapped``
        events (a split, or several swaps such as an aggregator's multi-hop
        route), or a ``FrontendFeeCharged`` after the ``Swapped`` (a fee split,
        whose ``Swapped`` amount is gross). A one-leg split without a fee
        decodes correctly as a regular swap.
        """
        receipt = await self.client.wait_for_transaction(tx_hash)
        if receipt["status"] != 1:
            raise TransactionRevertedError(tx_hash, receipt)

        events = self._swap_events(receipt["logs"])
        swapped = [args for name, args in events if name == "Swapped"]
        if not swapped:
            raise MissingEventError(tx_hash, "Swapped")
        if len(swapped) > 1:
            raise InvalidInputError(
                f"transaction {tx_hash} emitted {len(swapped)} router Swapped events: "
                "a split swap (decode it with wait_for_split_swap) or several swaps "
                "in one transaction"
            )
        # A regular fee swap charges the fee before emitting Swapped (net); a
        # split emits Swapped (gross) first and charges the fee at the end.
        if _fee_follows_swapped(events):
            raise InvalidInputError(
                f"transaction {tx_hash} charged its frontend fee after Swapped, so it is a "
                "split swap whose Swapped amount is gross: decode it with wait_for_split_swap"
            )

        args = swapped[0]
        return SwapResult(
            hash=tx_hash,
            receipt=receipt,
            amount_in=args["amountIn"],
            amount_out=args["amountOut"],
            executed_venue=to_checksum_address(args["marketMaker"]),
            recipient=to_checksum_address(args["recipient"]),
            fee=_fee_charged(_fee_event(events)),
        )

    async def swap_split(self, params: SwapParams, opts: SplitSwapOptions | None = None) -> str:
        """Split the swap across up to ``MAX_LEGS`` venues, planned on-chain.

        Sends ``swapSplitV1``, or ``swapSplitWithFeeV1`` when
        ``opts.frontend_fee`` is set. The router probes every whitelisted venue,
        fills up to ``MAX_LEGS`` propAMM legs and routes any remainder (plus the
        input of any leg that fails) to Uniswap V3 as one leg.
        ``params.amount_out_min`` (net of the fee) bounds the total output and
        is the only protection against a worse plan at execution time.
        """
        opts = opts or SplitSwapOptions()
        function = self._split_function(params, opts.frontend_fee)
        value = params.amount_in if _eq(params.token_in, ETH_SENTINEL) else None
        return await self._send(function, value, self.gas_limit_for_split(opts))

    async def swap_split_and_wait(
        self, params: SwapParams, opts: SplitSwapOptions | None = None
    ) -> SplitSwapResult:
        """Same as :meth:`swap_split`, but waits for the receipt and decodes the legs."""
        return await self.wait_for_split_swap(await self.swap_split(params, opts))

    async def wait_for_split_swap(self, tx_hash: str) -> SplitSwapResult:
        """Wait until a split swap is mined and decode every leg from the router's events.

        Each router ``Swapped`` event is one leg, in execution order;
        ``FrontendFeeCharged`` (when present, after the legs) is the fee.
        ``amount_out`` is the legs' output minus the fee, as emitted. For a fee
        split whose output token takes a cut on transfer, the recipient receives
        less: the router measures that amount but does not emit it.

        Expects exactly one split. Raises if the transaction reverted, emitted
        no ``Swapped`` event, or its router events are not one split (legs that
        disagree on sender, tokens or recipient, a fee charged before a
        ``Swapped``, or several fees). Several router swaps by the same sender
        for the same pair and recipient in one transaction (e.g. batched by a
        wallet contract) cannot be separated and are reported as one split.
        """
        receipt = await self.client.wait_for_transaction(tx_hash)
        if receipt["status"] != 1:
            raise TransactionRevertedError(tx_hash, receipt)

        legs, swap, fee_event = self._split_outcome(receipt["logs"])
        if swap is None:
            raise MissingEventError(tx_hash, "Swapped")
        fee = _fee_charged(fee_event)
        gross = sum(leg.amount_out for leg in legs)
        if fee is not None and fee.amount > gross:
            raise ClientError(f"transaction {tx_hash} charged a fee of {fee.amount} on {gross}")
        return SplitSwapResult(
            hash=tx_hash,
            receipt=receipt,
            amount_in=sum(leg.amount_in for leg in legs),
            amount_out=gross - (fee.amount if fee else 0),
            legs=legs,
            recipient=to_checksum_address(swap["recipient"]),
            fee=fee,
        )

    def gas_limit_for_split(self, opts: SplitSwapOptions | None = None) -> int:
        """The gas limit :meth:`swap_split` attaches for these options.

        ``opts.gas_limit`` when set, else the hardcoded default for
        ``swapSplitV1`` / ``swapSplitWithFeeV1`` from ``GAS_LIMIT_BY_FUNCTION``.
        No RPC call.
        """
        opts = opts or SplitSwapOptions()
        if opts.gas_limit is not None:
            return opts.gas_limit
        plain, with_fee = _SPLIT_FUNCS
        return GAS_LIMIT_BY_FUNCTION[with_fee if opts.frontend_fee else plain]

    # ------ ERC-20 ------

    async def approve(self, token: str, amount: int) -> str:
        """Approve the router to pull ``amount`` of ``token`` from the signer."""
        erc20 = self.client.contract(token, ERC20_ABI)
        return await self._send(erc20.functions.approve(self.address, amount))

    async def allowance(self, token: str, owner: str) -> int:
        """Current router allowance of ``token`` granted by ``owner``."""
        erc20 = self.client.contract(token, ERC20_ABI)
        return await erc20.functions.allowance(to_checksum_address(owner), self.address).call()

    # ------ Views ------

    async def fallback_swap_router(self) -> ChecksumAddress:
        """The Uniswap fallback "venue" address (dynamic router configuration)."""
        return await self._contract.functions.fallbackSwapRouter().call()

    async def fallback_quoter(self) -> ChecksumAddress:
        return await self._contract.functions.fallbackQuoter().call()

    async def fallback_fee(self) -> int:
        return await self._contract.functions.fallbackFee().call()

    async def get_pair_fee(self, token_a: str, token_b: str) -> int:
        """Raw per-pair fee override (0 if unset). Order-independent."""
        return await self._contract.functions.getPairFee(token_a, token_b).call()

    async def resolved_fee(self, token_in: str, token_out: str) -> int:
        """Effective Uniswap V3 fallback tier for a pair (override or global)."""
        return await self._contract.functions.resolvedFee(token_in, token_out).call()

    async def is_whitelisted_venue(self, venue: str) -> bool:
        return await self._contract.functions.isWhitelistedVenue(venue).call()

    async def get_whitelisted_venues(self) -> list[ChecksumAddress]:
        """Every whitelisted propAMM venue (excludes the Uniswap fallback)."""
        return await self._contract.functions.getWhitelistedVenues().call()

    async def paused(self) -> bool:
        return await self._contract.functions.paused().call()

    async def is_split_available(self) -> bool:
        """Whether the whitelist fits ``max_split_venues``; past it, both split
        entrypoints revert ``TooManyVenues``. It checks nothing else: while the
        router is paused they revert ``EnforcedPause()`` regardless.
        """
        return await self._contract.functions.isSplitAvailable().call()

    async def max_split_venues(self) -> int:
        """Largest whitelist a split swap will plan over."""
        return await self._contract.functions.maxSplitVenues().call()

    # ------ Internals ------

    async def _send(
        self, function: Any, value: int | None = None, gas_limit: int | None = None
    ) -> str:
        """Send via the client, naming any router custom error in the revert."""
        try:
            return await self.client.send(function, value, gas_limit)
        except RevertError as error:
            raise _named_revert(error) from error

    def _split_function(self, params: SwapParams, fee: FrontendFee | None) -> Any:
        """The ``swapSplitV1`` call, or ``swapSplitWithFeeV1`` with ``fee`` (validated)."""
        args = params._values()
        if fee is not None:
            _validate_fee(fee)
            args.append((fee.bps, parse_address(fee.recipient)))
        plain, with_fee = _SPLIT_FUNCS
        return getattr(self._contract.functions, with_fee if fee else plain)(*args)

    def _swap_events(self, logs: list) -> list[tuple[str, dict[str, Any]]]:
        """This router's ``Swapped`` and ``FrontendFeeCharged`` events, in log order.

        Each is ``(name, args)``. Takes receipt logs (``HexBytes`` fields) or
        ``eth_simulateV1`` logs (hex strings) alike; logs from other contracts
        and other events are skipped, and a malformed router log raises.
        """
        events = []
        for log in logs:
            if not _eq(log["address"], self.address):
                continue
            for name in _SWAP_EVENTS:
                try:
                    topics = [_as_bytes(topic) for topic in log["topics"]]
                    args = decode_event(name, topics, _as_bytes(log["data"]))
                except (ValueError, DecodingError) as exc:
                    raise ClientError(f"router emitted a malformed {name} log: {exc}") from exc
                if args is not None:
                    events.append((name, args))
                    break
        return events

    def _split_outcome(
        self, logs: list
    ) -> tuple[list[SplitLeg], dict[str, Any] | None, dict[str, Any] | None]:
        """A split swap's legs, the args its legs share, and its fee event's args.

        The shared args are one leg's ``Swapped`` args (every leg agrees on
        sender, tokens and recipient), or ``None`` when there is no router
        ``Swapped`` event; the caller decides how to fail. The fee is the
        ``FrontendFeeCharged`` args, or ``None`` when no fee was charged.
        """
        events = self._swap_events(logs)
        names = [name for name, _ in events]
        if (
            "FrontendFeeCharged" in names
            and "Swapped" in names[names.index("FrontendFeeCharged") :]
        ):
            raise InvalidInputError(
                "a router FrontendFeeCharged precedes a Swapped: that is a regular fee swap "
                "or several swaps, not one split"
            )
        swapped = [args for name, args in events if name == "Swapped"]
        shared = {
            (args["sender"], args["tokenIn"], args["tokenOut"], args["recipient"])
            for args in swapped
        }
        if len(shared) > 1:
            raise InvalidInputError(
                "router Swapped events disagree on sender, tokens or recipient: "
                "the transaction holds more than one swap"
            )
        legs = [
            SplitLeg(
                venue=to_checksum_address(args["marketMaker"]),
                amount_in=args["amountIn"],
                amount_out=args["amountOut"],
            )
            for args in swapped
        ]
        return legs, (swapped[0] if swapped else None), _fee_event(events)

    async def _resolve_snapshot(self, opts: QuoteOptions) -> OverridesSnapshot | None:
        """Resolve a quote's override options down to a single snapshot.

        Split out of :meth:`_resolve_overrides` so a multi-venue caller can pull
        one snapshot and price every venue against it.
        """
        chosen = opts.overrides
        if chosen is None:
            return None
        if chosen is _ATTACHED:
            return await self.overrides.get_overrides()
        if isinstance(chosen, OverridesSource):
            return await chosen.get_overrides()
        if isinstance(chosen, OverridesSnapshot):
            return chosen
        return await self.overrides.get_overrides()

    async def _resolve_overrides(self, opts: QuoteOptions) -> dict[str, Any] | None:
        """Resolve a quote's override options into ``eth_call`` override kwargs.

        Returns ``None`` when no overrides apply (the quote runs via web3's
        plain ``.call()``). The snapshot's block number and timestamp are
        attached only alongside overrides — venues revert when the simulated
        block context doesn't match their pushed state. The timestamp is the
        slot's canonical block time (``genesis + slot*12``), falling back to the
        emit time when no slot is present; venues validate ``block.timestamp``
        against the state they pushed, which is keyed to the slot.
        """
        snapshot = await self._resolve_snapshot(opts)
        if snapshot is None:
            return None
        state = to_state_override(snapshot, bebop_default=opts.bebop_default)
        if not state:
            return None

        overrides: dict[str, Any] = {"state_override": state, "block_number": snapshot.block_number}
        block_timestamp = _block_time_secs(snapshot)
        if block_timestamp is not None:
            overrides["block_timestamp"] = block_timestamp
        return overrides


def _block_time_secs(snapshot: OverridesSnapshot) -> int | None:
    """Canonical block time (seconds) from the beacon slot; emit time as fallback."""
    if snapshot.slot is not None:
        return BEACON_GENESIS_TS + snapshot.slot * SECS_PER_SLOT
    if snapshot.timestamp_ns is not None:
        return snapshot.timestamp_ns // 1_000_000_000
    return None


def _venue_dispatch(venues: list[str] | None) -> tuple[str, list]:
    """Resolve a venue restriction into the selector mode and its leading args.

    A single venue targets the direct ``Venue`` entrypoint, several the
    ``SelectedVenues`` one. Empty restrictions raise — omit ``venues`` instead.
    """
    if venues is None:
        return "all", []
    if len(venues) == 0:
        raise InvalidInputError("venues must not be empty — omit it to use every whitelisted venue")
    if len(venues) == 1:
        return "single", [to_checksum_address(venues[0])]
    return "selected", [[to_checksum_address(v) for v in venues]]


def _validate_fee(fee: FrontendFee) -> None:
    """Raise ``InvalidInputError`` unless ``bps`` is in [1, MAX_FEE_BPS] and the
    recipient is a valid, non-zero address.
    """
    if not isinstance(fee.bps, int) or fee.bps < 1 or fee.bps > MAX_FEE_BPS:
        raise InvalidInputError(f"fee bps must be an integer in [1, {MAX_FEE_BPS}], got {fee.bps}")
    if parse_address(fee.recipient).lower() == ADDRESS_ZERO:
        raise InvalidInputError("fee recipient must not be the zero address")


def _named_revert(error: RevertError) -> RevertError:
    """Name a revert against the contract's custom errors when possible.

    On a match, the decoded name (e.g. ``UnknownVenue()``) becomes the message;
    otherwise the original error (which carries the node's message) is kept.
    """
    if error.data is None:
        return error
    named = name_error(error.data)
    if named is None:
        return error
    return RevertError(named, error.data)


def _require_approved(step: str, call: SimulatedCall) -> None:
    """Raise unless a simulated ``approve`` succeeded and returned true or nothing."""
    if not call.success:
        revert = call.revert or RevertError("execution reverted")
        raise RevertError(f"simulated {step} reverted: {revert.message}", revert.data)
    data = call.return_data
    if data and (len(data) != 32 or int.from_bytes(data, "big") != 1):
        raise RevertError(f"simulated {step} returned 0x{data.hex()}, not true")


def _fee_event(events: list[tuple[str, dict[str, Any]]]) -> dict[str, Any] | None:
    """The args of the router's ``FrontendFeeCharged`` among ``events``; more than one raises."""
    fees = [args for name, args in events if name == "FrontendFeeCharged"]
    if len(fees) > 1:
        raise InvalidInputError(
            f"expected at most one router FrontendFeeCharged event, got {len(fees)}: "
            "the transaction holds more than one swap"
        )
    return fees[0] if fees else None


def _fee_charged(fee_event: dict[str, Any] | None) -> FeeCharged | None:
    if fee_event is None:
        return None
    return FeeCharged(
        recipient=to_checksum_address(fee_event["feeRecipient"]), amount=fee_event["feeAmount"]
    )


def _fee_follows_swapped(events: list[tuple[str, dict[str, Any]]]) -> bool:
    names = [name for name, _ in events]
    return "Swapped" in names and "FrontendFeeCharged" in names[names.index("Swapped") :]


def _eq(a: str, b: str) -> bool:
    return a.lower() == b.lower()


def _as_bytes(value: bytes | str) -> bytes:
    """Log fields as bytes: receipts carry ``HexBytes``, ``eth_simulateV1`` hex strings."""
    if isinstance(value, (bytes, bytearray)):
        return bytes(value)
    return bytes.fromhex(value[2:] if value.startswith(("0x", "0X")) else value)
