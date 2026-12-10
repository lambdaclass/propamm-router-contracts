// SPDX-License-Identifier: MIT
pragma solidity ^0.8.35;

import {IERC20} from "@openzeppelin/contracts/token/ERC20/IERC20.sol";
import {SafeERC20} from "@openzeppelin/contracts/token/ERC20/utils/SafeERC20.sol";
import {EnumerableSet} from "@openzeppelin/contracts/utils/structs/EnumerableSet.sol";
import {ERC165Checker} from "@openzeppelin/contracts/utils/introspection/ERC165Checker.sol";
import {ReentrancyGuardTransient} from "@openzeppelin/contracts/utils/ReentrancyGuardTransient.sol";
import {UUPSUpgradeable} from "@openzeppelin/contracts-upgradeable/proxy/utils/UUPSUpgradeable.sol";
import {Initializable} from "@openzeppelin/contracts-upgradeable/proxy/utils/Initializable.sol";
import {
    AccessManagedUpgradeable
} from "@openzeppelin/contracts-upgradeable/access/manager/AccessManagedUpgradeable.sol";
import {PausableUpgradeable} from "@openzeppelin/contracts-upgradeable/utils/PausableUpgradeable.sol";
import {IPropAMMRouter} from "./interfaces/IPropAMMRouter.sol";
import {IPropAMM} from "./interfaces/IPropAMM.sol";
import {IPropAMMFillable} from "./interfaces/IPropAMMFillable.sol";
import {IWETH} from "./interfaces/IWETH.sol";
import {UniV3Router} from "./libraries/UniV3Router.sol";
import {FrontendFees} from "./libraries/FrontendFees.sol";
import {SplitPlanner} from "./libraries/SplitPlanner.sol";
import {ETH_SENTINEL, USDC, USDT, WETH} from "./libraries/Constants.sol";
import "./libraries/Errors.sol";
import "./libraries/Events.sol";

/// @title PropAMMRouter
/// @notice Routes single-hop swaps to a propAMM and falls back through a fallback
/// venue if the chosen venue reverts.
/// @dev Designed to live behind a UUPS proxy. The fallback path is wired at
/// initialization via `fallbackSwapRouter` and `fallbackQuoter`
contract PropAMMRouter is
    IPropAMMRouter,
    ReentrancyGuardTransient,
    Initializable,
    PausableUpgradeable,
    AccessManagedUpgradeable,
    UUPSUpgradeable
{
    using SafeERC20 for IERC20;
    using EnumerableSet for EnumerableSet.AddressSet;

    /// @notice Fallback venue address.
    /// Settable (access-controlled) via `setFallbackSwapRouter`.
    address public fallbackSwapRouter;
    /// @notice Fallback venue address used to price the fallback route.
    /// Settable (access-controlled) via `setFallbackQuoter`.
    address public fallbackQuoter;
    /// @notice Fee for the fallback venue.
    uint24 public fallbackFee;
    /// @notice Per-pair Uniswap V3 fallback fee override, keyed by the sorted
    /// token pair (see `_pairKey`). A value of 0 means "unset" — the pair resolves
    /// to the global `fallbackFee`. Settable (access-controlled) via `setPairFee` / `setPairFees`.
    mapping(bytes32 pairKey => uint24 fee) private _pairFee;
    /// @notice Whitelist of propAMM venues the router may route through. This is
    /// the authoritative check for whether an address may be used as a propAMM
    /// (`_isVenue`, `quoteVenueV1`, `_dispatchVenue`): a venue de-listed here is
    /// skipped by every selection path and rejected on every explicit path. As an
    /// enumerable set it is also the source of candidates iterated by
    /// `_pickBestPropAMM`, so a venue added via `addVenue` is automatically
    /// considered by `swapV1` / `quoteV1` without a contract upgrade. The Uniswap
    /// V3 fallback (`fallbackSwapRouter`) is the always-available safety net and is
    /// intentionally NOT a member — it is accepted independently of this set.
    /// Starts empty (`initialize` seeds no venues) and is managed (access-controlled)
    /// via `addVenue` / `removeVenue`, so its size (and thus the
    /// `_pickBestPropAMM` loop bound) is trusted to stay small.
    /// @dev Appended after the original state variables to keep the upgradeable
    /// storage layout append-only.
    EnumerableSet.AddressSet private _whitelistedVenues;
    /// @notice Largest whitelist `swapSplitV1` / `swapSplitWithFeeV1` will plan
    /// over. Past it both revert `TooManyVenues` rather than truncate, because
    /// `EnumerableSet` ordering shifts on removal and a truncated probe set would
    /// be nondeterministic. Check `isSplitAvailable()` before listing a venue.
    /// Set to `DEFAULT_MAX_SPLIT_VENUES` (20) by `initialize` on a fresh deploy
    /// and by `initializeV3` on a proxy upgraded from the pre-split
    /// implementation; settable (access-controlled) via `setMaxSplitVenues`.
    /// @dev Replaces the former `MAX_SPLIT_VENUES = 12` constant. Declared after
    /// `_whitelistedVenues` so the layout stays strictly append-only: an upgraded
    /// proxy reads this slot as 0 until `initializeV3` runs.
    uint256 public maxSplitVenues;

    /// @dev Value `initialize` / `initializeV3` give `maxSplitVenues`.
    uint256 private constant DEFAULT_MAX_SPLIT_VENUES = 20;

    //------------//
    // Initialize //
    //------------//

    /// @custom:oz-upgrades-unsafe-allow constructor
    constructor() {
        _disableInitializers();
    }

    /// @dev Admits only a never-initialized proxy. Paired with `initialize`'s
    /// `reinitializer(3)`, which on its own would also accept an initialized
    /// proxy below version 3 (the live mainnet proxy is at version 2): a proxy
    /// upgraded onto this implementation without running `initializeV3` would
    /// then let anyone re-run `initialize` with their own authority. Must be
    /// listed BEFORE `reinitializer(3)`, which has already bumped the version to
    /// 3 by the time the function body runs.
    modifier onlyUninitialized() {
        require(_getInitializedVersion() == 0, InvalidInitialization());
        _;
    }

    /// @notice Initializes the router, pinning the fallback venue address
    /// and the `AccessManager` authority that governs administrative actions.
    /// @dev Fresh deploys only (`onlyUninitialized`). Uses `reinitializer(3)`
    /// rather than `initializer` so a fresh proxy lands directly on version 3 —
    /// the version `initializeV3` brings an upgraded proxy to — which leaves
    /// `initializeV3` permanently uncallable on it. Seeds every default itself,
    /// including `maxSplitVenues`.
    /// @param fallbackSwapRouter_ Address of fallback router used
    /// to execute the fallback swap. Reverts `ZeroAddress` if zero — it also
    /// doubles as the fallback venue sentinel, so a zero value would corrupt
    /// venue identity (`_isVenue`, `_pickBestVenue`, `_coreSwap`).
    /// @param fallbackQuoter_ Address of the fallback quoter used to quote
    /// the fallback swap off-chain. Reverts `ZeroAddress` if zero.
    /// @param authority_ The `AccessManager` instance that governs every
    /// `restricted` administrative entrypoint: `_authorizeUpgrade` (UUPS
    /// upgrades), the fallback and pair-fee setters, the split venue cap
    /// (`setMaxSplitVenues`), the venue whitelist (`addVenue` / `removeVenue`),
    /// `pause`/`unpause`, and `rescueTokens`.
    /// Which role may call each selector, the per-role execution delays, and the
    /// instant guardian pause are all configured on the manager itself — not
    /// here — so the router stays policy-agnostic. Reverts `ZeroAddress` if zero;
    /// `__AccessManaged_init` does not validate it and a zero authority would
    /// leave the contract permanently unmanageable.
    function initialize(address fallbackSwapRouter_, address fallbackQuoter_, address authority_)
        public
        onlyUninitialized
        reinitializer(3)
    {
        require(fallbackSwapRouter_ != address(0), ZeroAddress());
        require(fallbackQuoter_ != address(0), ZeroAddress());
        require(authority_ != address(0), ZeroAddress());

        fallbackSwapRouter = fallbackSwapRouter_;
        fallbackQuoter = fallbackQuoter_;
        fallbackFee = 3000;

        _seedDefaultPairFees();
        _setMaxSplitVenues(DEFAULT_MAX_SPLIT_VENUES);

        __AccessManaged_init(authority_);
        __Pausable_init();
    }

    /// @notice Migrates a proxy running the pre-split implementation to this one:
    /// sets `maxSplitVenues` to `DEFAULT_MAX_SPLIT_VENUES` (20). Intended to run
    /// ONLY as the payload of the upgrade itself:
    /// `upgradeToAndCall(newImpl, abi.encodeCall(PropAMMRouter.initializeV3, ()))`.
    /// @dev Version 3 because the live mainnet proxy is already at `Initializable`
    /// version 2: it was initialized at version 1, and an earlier upgrade ran a
    /// `reinitializer(2)` (`Initialized(2)` at block 25275594). A
    /// `reinitializer(2)` here would revert `InvalidInitialization` on that proxy
    /// and take the whole upgrade down with it. A proxy still at version 1 is
    /// admitted too.
    ///
    /// Deliberately NOT `restricted`; `reinitializer(3)` is its gate.
    /// `restricted` cannot work here: `upgradeToAndCall` delegatecalls this
    /// function, so the nested check runs against THIS selector. Through
    /// `AccessManager.execute` the caller is the manager, whose in-flight
    /// execution context covers only `upgradeToAndCall`; through a direct
    /// `upgradeToAndCall` by the role holder, this selector is unmapped and
    /// defaults to `ADMIN_ROLE`. Either way the upgrade would revert, and mapping
    /// the selector on an already-configured manager goes through its target
    /// admin delay. Why the missing role check leaves nothing to hijack:
    ///  - it takes no arguments, so any call can only ever write the default;
    ///  - run as the upgrade payload, it moves the proxy to version 3 in the
    ///    same transaction as the upgrade, so no one else can reach it first;
    ///  - a fresh deploy is already at version 3 (`initialize`), and the bare
    ///    implementation is disabled, so it reverts `InvalidInitialization` there.
    /// Upgrading a proxy WITHOUT this payload leaves the split capped at 0
    /// (every split reverts `TooManyVenues` while any venue is listed) until
    /// someone — anyone — calls this, which can still only write 20. In that
    /// state, call this BEFORE any `setMaxSplitVenues`: until it runs, it can
    /// still overwrite a cap set in between.
    function initializeV3() external reinitializer(3) {
        _setMaxSplitVenues(DEFAULT_MAX_SPLIT_VENUES);
    }

    /// @notice Seeds the deep mainnet Uniswap V3 fallback fee tiers so a
    /// from-scratch deploy is configured without a separate owner-run seeding step.
    /// @dev Routes through `_setPairFee`, so each seeded pair clears the same
    /// validation and emits `PairFeeUpdated(tokenA, tokenB, 0, fee)` — an indexer
    /// sees the initial config exactly as if the owner had set it. Tiers are the
    /// deepest live mainnet pools: stable/stable at 0.01%, ETH/stable at 0.05%.
    function _seedDefaultPairFees() private {
        _setPairFee(USDT, USDC, 100); // stablecoin pair — deepest at 0.01%
        _setPairFee(USDT, WETH, 500); // ETH/stable — deepest at 0.05%
        _setPairFee(USDC, WETH, 500); // ETH/stable — deepest at 0.05%
    }

    //------//
    // Swap //
    //------//

    /// @inheritdoc IPropAMMRouter
    /// @dev Picks the best-quoting whitelisted propAMM via `_pickBestPropAMM`, then
    /// executes through `_coreSwap`. Routes straight to the Uniswap fallback when
    /// no propAMM can be priced or the best propAMM quote is below `amountOutMin`.
    /// Quotes are advisory: `_coreSwap` enforces `amountOutMin` against the delivered
    /// balance delta and engages the Uniswap fallback there if the chosen propAMM under-delivers.
    function swapV1(
        address tokenIn,
        address tokenOut,
        uint256 amountIn,
        uint256 amountOutMin,
        address recipient,
        uint256 deadline
    ) external payable whenNotPaused nonReentrant returns (uint256 amountOut, address executedVenue) {
        (uint256 bestQuote, address venue) = _pickBestPropAMM(tokenIn, tokenOut, amountIn);
        if (venue == address(0) || bestQuote < amountOutMin) {
            venue = fallbackSwapRouter;
        }

        (amountOut, executedVenue) = _coreSwap(venue, tokenIn, tokenOut, amountIn, amountOutMin, recipient, deadline);
        _emitSwapped(executedVenue, tokenIn, tokenOut, amountIn, amountOut, recipient);
    }

    /// @inheritdoc IPropAMMRouter
    /// @dev Validates `fee`, grosses up the net `amountOutMin` so the user still nets
    /// at least their minimum, routes the swap to this contract, then forwards the fee
    /// and the net. Emits `Swapped` with the net amount and the real `recipient`.
    /// `whenNotPaused`/`nonReentrant` like `swapV1`.
    function swapWithFeeV1(
        address tokenIn,
        address tokenOut,
        uint256 amountIn,
        uint256 amountOutMin,
        address recipient,
        uint256 deadline,
        FrontendFee calldata fee
    ) external payable whenNotPaused nonReentrant returns (uint256 amountOut, address executedVenue) {
        FrontendFees._validateFee(fee);

        uint256 grossMin = FrontendFees._grossUp(amountOutMin, fee.bps);
        (uint256 bestQuote, address venue) = _pickBestPropAMM(tokenIn, tokenOut, amountIn);
        if (venue == address(0) || bestQuote < grossMin) {
            venue = fallbackSwapRouter;
        }

        uint256 delivered;
        (delivered, executedVenue) = _coreSwap(venue, tokenIn, tokenOut, amountIn, grossMin, address(this), deadline);

        amountOut = FrontendFees._skimAndDisburse(tokenOut, delivered, fee, recipient, amountOutMin);
        _emitSwapped(executedVenue, tokenIn, tokenOut, amountIn, amountOut, recipient);
    }

    /// @inheritdoc IPropAMMRouter
    /// @dev Swaps via the `venue`. It must be a callable venue or the
    /// fallback venue named by the `fallbackSwapRouter` address.
    function swapViaVenueV1(
        address venue,
        address tokenIn,
        address tokenOut,
        uint256 amountIn,
        uint256 amountOutMin,
        address recipient,
        uint256 deadline
    ) public payable whenNotPaused nonReentrant returns (uint256 amountOut, address executedVenue) {
        require(_isVenue(venue), UnknownVenue());

        (amountOut, executedVenue) = _coreSwap(venue, tokenIn, tokenOut, amountIn, amountOutMin, recipient, deadline);
        _emitSwappedViaVenue(executedVenue, venue, tokenIn, tokenOut, amountIn, amountOut, recipient);
    }

    /// @inheritdoc IPropAMMRouter
    /// @dev Like `swapViaVenueV1` plus the fee skim; the underlying
    /// swap is routed to this contract, then fee + net are forwarded.
    /// Reverts `UnknownVenue` if `venue` is neither a whitelisted propAMM
    /// nor the fallback address.
    function swapViaVenueWithFeeV1(
        address venue,
        address tokenIn,
        address tokenOut,
        uint256 amountIn,
        uint256 amountOutMin,
        address recipient,
        uint256 deadline,
        FrontendFee calldata fee
    ) external payable whenNotPaused nonReentrant returns (uint256 amountOut) {
        FrontendFees._validateFee(fee);
        require(_isVenue(venue), UnknownVenue());

        uint256 grossMin = FrontendFees._grossUp(amountOutMin, fee.bps);
        (uint256 delivered, address executedVenue) =
            _coreSwap(venue, tokenIn, tokenOut, amountIn, grossMin, address(this), deadline);

        amountOut = FrontendFees._skimAndDisburse(tokenOut, delivered, fee, recipient, amountOutMin);
        _emitSwappedViaVenue(executedVenue, venue, tokenIn, tokenOut, amountIn, amountOut, recipient);
    }

    /// @inheritdoc IPropAMMRouter
    /// @dev Requotes ONLY the caller-supplied `venues` on-chain via
    /// `_pickBestVenueFrom` and attempts to swap via the best-quoting one;
    /// quotes are advisory, so `amountOutMin` is enforced at execution by
    /// `_coreSwap`. When no venue can be priced (or the attempted venue fails
    /// to fill), `_coreSwap` falls back to swapping via Uniswap V3.
    function swapViaSelectedVenuesV1(
        address[] calldata venues,
        address tokenIn,
        address tokenOut,
        uint256 amountIn,
        uint256 amountOutMin,
        address recipient,
        uint256 deadline
    ) public payable whenNotPaused nonReentrant returns (uint256 amountOut, address executedVenue) {
        (uint256 bestQuote, address venue) = _pickBestVenueFrom(venues, tokenIn, tokenOut, amountIn);

        if (venue == address(0) || bestQuote < amountOutMin) {
            venue = fallbackSwapRouter;
        }

        (amountOut, executedVenue) = _coreSwap(venue, tokenIn, tokenOut, amountIn, amountOutMin, recipient, deadline);
        _emitSwappedViaSelectedVenues(executedVenue, venues, tokenIn, tokenOut, amountIn, amountOut, recipient);
    }

    /// @inheritdoc IPropAMMRouter
    /// @dev Like `swapViaSelectedVenuesV1` plus the fee skim; requotes
    /// only `venues`, grosses up the net min, routes the swap to this contract, then forwards
    /// fee + net.
    function swapViaSelectedVenuesWithFeeV1(
        address[] calldata venues,
        address tokenIn,
        address tokenOut,
        uint256 amountIn,
        uint256 amountOutMin,
        address recipient,
        uint256 deadline,
        FrontendFee calldata fee
    ) external payable whenNotPaused nonReentrant returns (uint256 amountOut, address executedVenue) {
        FrontendFees._validateFee(fee);

        uint256 grossMin = FrontendFees._grossUp(amountOutMin, fee.bps);
        (uint256 bestQuote, address venue) = _pickBestVenueFrom(venues, tokenIn, tokenOut, amountIn);

        if (venue == address(0) || bestQuote < grossMin) {
            venue = fallbackSwapRouter;
        }

        uint256 delivered;
        (delivered, executedVenue) = _coreSwap(venue, tokenIn, tokenOut, amountIn, grossMin, address(this), deadline);

        amountOut = FrontendFees._skimAndDisburse(tokenOut, delivered, fee, recipient, amountOutMin);
        _emitSwappedViaSelectedVenues(executedVenue, venues, tokenIn, tokenOut, amountIn, amountOut, recipient);
    }

    /// @notice Pulls funds once and executes a swap, attempting `venue` first
    /// and recovering via the fallback if it fails.
    /// @dev Shared core for all the public swap entrypoints; unguarded so each
    /// of them can apply `whenNotPaused`/`nonReentrant` without
    /// re-entering the guard through one another. The swap event is emitted by
    /// the calling entrypoint (not here): the fee entrypoints log the net
    /// amount and real recipient, and each call shape logs its own event.
    /// @param venue The propAMM to attempt first, or `fallbackSwapRouter`.
    /// @param tokenIn The address of the token being sold.
    /// @param tokenOut The address of the token being bought.
    /// @param amountIn The exact amount of `tokenIn` to sell.
    /// @param amountOutMin The minimum acceptable amount of `tokenOut`.
    /// @param recipient The address that will receive `tokenOut`.
    /// @param deadline Unix timestamp after which the swap is no longer valid.
    /// @return amountOut The amount of `tokenOut` delivered to `recipient`.
    /// @return executedVenue The propAMM that filled the swap, or
    /// `fallbackSwapRouter` when the fallback ran.
    function _coreSwap(
        address venue,
        address tokenIn,
        address tokenOut,
        uint256 amountIn,
        uint256 amountOutMin,
        address recipient,
        uint256 deadline
    ) internal returns (uint256 amountOut, address executedVenue) {
        require(block.timestamp <= deadline, Expired());

        address tokenIn_ = tokenIn;
        address payer = msg.sender;
        if (tokenIn == ETH_SENTINEL) {
            // If tokenIn is ETH, we wrap it and use WETH as the tokenIn for swap
            require(msg.value == amountIn, InvalidValue(amountIn, msg.value));
            IWETH(WETH).deposit{value: msg.value}();
            tokenIn_ = WETH;
            payer = address(this);
        } else {
            require(msg.value == 0, InvalidValue(0, msg.value));
        }

        address tokenOut_ = tokenOut;
        address recipient_ = recipient;
        if (tokenOut == ETH_SENTINEL) {
            tokenOut_ = WETH;
            recipient_ = address(this);
        }

        require(tokenIn_ != tokenOut_, IdenticalTokens());

        uint256 prevTokenOutBalance = IERC20(tokenOut_).balanceOf(recipient_);

        if (venue != fallbackSwapRouter) {
            try this._dispatchVenue(
                venue, tokenIn_, tokenOut_, amountIn, amountOutMin, payer, recipient_, deadline, prevTokenOutBalance
            ) returns (
                uint256 amountOut_
            ) {
                if (tokenOut == ETH_SENTINEL) {
                    _sendWrappedETH(recipient, amountOut_);
                }

                return (amountOut_, venue);
            } catch {
                // Fall through to the Uniswap V3 fallback below.
            }
        }

        // Uniswap is pull-based, so the router needs to pull the tokens from the sender.
        // If the input token is ETH, it was already wrapped and the router already
        // has the WETH.
        if (tokenIn != ETH_SENTINEL) {
            IERC20(tokenIn_).safeTransferFrom(msg.sender, address(this), amountIn);
        }
        UniV3Router.swapExactIn(
            tokenIn_,
            tokenOut_,
            resolvedFee(tokenIn_, tokenOut_),
            amountIn,
            amountOutMin,
            recipient_,
            fallbackSwapRouter
        );
        amountOut = IERC20(tokenOut_).balanceOf(recipient_) - prevTokenOutBalance;
        require(amountOut >= amountOutMin, InsufficientOutput(amountOutMin, amountOut));

        if (tokenOut == ETH_SENTINEL) {
            _sendWrappedETH(recipient, amountOut);
        }

        return (amountOut, fallbackSwapRouter);
    }

    /// @notice Executes a swap on a venue, sourcing `tokenIn` from `payer`.
    /// @dev Reverts `UnknownVenue` for non-whitelisted addresses, or
    /// bubbles up the underlying propAMM router's revert.
    /// @param venue The venue to route the swap through.
    /// @param tokenIn The address of the token being sold.
    /// @param tokenOut The address of the token being bought.
    /// @param amountIn The exact amount of `tokenIn` to sell.
    /// @param amountOutMin The minimum acceptable amount of `tokenOut`; an
    /// under-fill below this triggers a revert here so the fallback engages.
    /// @param payer Account `tokenIn` is taken from: the router (`address(this)`)
    /// commonly for wrapped ETH, otherwise the caller.
    /// @param recipient The address that will receive `tokenOut`.
    /// @param deadline Unix timestamp after which the swap is no longer valid;
    /// @param prevTokenOutBalance `recipient`'s `tokenOut` balance snapshotted
    /// by `_coreSwap` before this call, passed through so the delivered delta
    /// can be computed without re-reading the pre-balance.
    /// @return amountOut The amount of `tokenOut` delivered to `recipient`,
    /// measured as the balance delta against `prevTokenOutBalance`.
    function _dispatchVenue(
        address venue,
        address tokenIn,
        address tokenOut,
        uint256 amountIn,
        uint256 amountOutMin,
        address payer,
        address recipient,
        uint256 deadline,
        uint256 prevTokenOutBalance
    ) external returns (uint256 amountOut) {
        require(msg.sender == address(this), OnlySelf());
        // `_coreSwap` only reaches here for a non-fallback venue; it must be a
        // whitelisted propAMM. A de-listed venue reverts so the catch arm in
        // `_coreSwap` engages the Uniswap fallback.
        require(isWhitelistedVenue(venue), UnknownVenue());

        // Push-payment model: transfer `tokenIn` first, then let the venue
        // consume it and deliver `tokenOut` straight to `recipient`. A revert
        // (or an under-delivery caught below) rolls back this transfer via the
        // `_coreSwap` self-call `try/catch` and engages the Uniswap fallback.
        if (payer == address(this)) {
            IERC20(tokenIn).safeTransfer(venue, amountIn);
        } else {
            IERC20(tokenIn).safeTransferFrom(payer, venue, amountIn);
        }
        IPropAMM(venue).swap(tokenIn, tokenOut, amountIn, amountOutMin, recipient, deadline);

        amountOut = IERC20(tokenOut).balanceOf(recipient) - prevTokenOutBalance;
        require(amountOut >= amountOutMin, InsufficientOutput(amountOutMin, amountOut));

        return amountOut;
    }

    /// @notice Unwrap `amount` WETH into ETH and send it to `to`.
    /// @dev Reverts `ETHTransferFailed` if the transfer failed.
    /// @param to Account that will receive the ETH.
    /// @param amount Amount of WETH to unwrap and send.
    function _sendWrappedETH(address to, uint256 amount) private {
        IWETH(WETH).withdraw(amount);
        if (to != address(this)) {
            (bool ok,) = to.call{value: amount}("");
            require(ok, ETHTransferFailed());
        }
    }

    /// @notice Logs a completed swap.
    /// @dev Wraps the `Swapped` emit so the calling entrypoint does not carry
    /// the event's arguments live on its (already param-heavy) stack at the
    /// emit site — avoids a stack-too-deep without enabling `viaIR`. Called
    /// from the public swap entrypoints after `_coreSwap` returns. `msg.sender`
    /// is read here and equals the entrypoint's caller, since internal calls
    /// preserve the message context.
    /// @param marketMaker The venue that filled, or `fallbackSwapRouter`. Placed
    /// first (not in `Swapped`'s field order) so the deepest `_coreSwap` local
    /// (`venue`) is read at the shallowest stack reach — another stack-too-deep
    /// guard. The helper maps params to the event's field order internally.
    /// @param tokenIn The token sold.
    /// @param tokenOut The token bought.
    /// @param amountIn The exact amount of `tokenIn` pulled from the caller.
    /// @param amountOut The amount of `tokenOut` delivered to `recipient`.
    /// @param recipient The address that received `tokenOut`.
    function _emitSwapped(
        address marketMaker,
        address tokenIn,
        address tokenOut,
        uint256 amountIn,
        uint256 amountOut,
        address recipient
    ) private {
        emit Swapped(msg.sender, tokenIn, tokenOut, amountIn, amountOut, recipient, marketMaker);
    }

    /// @notice Logs a completed pinned-venue swap.
    /// @dev `_emitSwapped` for the `swapViaVenue*` entrypoints, same stack
    /// rationale, plus the venue the caller pinned.
    /// @param marketMaker The venue that filled, or `fallbackSwapRouter`.
    /// @param venue The venue the caller asked for.
    /// @param tokenIn The token sold.
    /// @param tokenOut The token bought.
    /// @param amountIn The exact amount of `tokenIn` pulled from the caller.
    /// @param amountOut The amount of `tokenOut` delivered to `recipient`.
    /// @param recipient The address that received `tokenOut`.
    function _emitSwappedViaVenue(
        address marketMaker,
        address venue,
        address tokenIn,
        address tokenOut,
        uint256 amountIn,
        uint256 amountOut,
        address recipient
    ) private {
        emit SwappedViaVenue(msg.sender, tokenIn, tokenOut, amountIn, amountOut, recipient, marketMaker, venue);
    }

    /// @notice Logs a completed selected-venues swap.
    /// @dev `_emitSwapped` for the `swapViaSelectedVenues*` entrypoints, same
    /// stack rationale, plus the candidates the caller offered.
    /// @param marketMaker The venue that filled, or `fallbackSwapRouter`.
    /// @param venues The caller-supplied candidate venues, as passed.
    /// @param tokenIn The token sold.
    /// @param tokenOut The token bought.
    /// @param amountIn The exact amount of `tokenIn` pulled from the caller.
    /// @param amountOut The amount of `tokenOut` delivered to `recipient`.
    /// @param recipient The address that received `tokenOut`.
    function _emitSwappedViaSelectedVenues(
        address marketMaker,
        address[] calldata venues,
        address tokenIn,
        address tokenOut,
        uint256 amountIn,
        uint256 amountOut,
        address recipient
    ) private {
        emit SwappedViaSelectedVenues(
            msg.sender, tokenIn, tokenOut, amountIn, amountOut, recipient, marketMaker, venues
        );
    }

    // We don't accept plain transfers from accounts. They should use `swap*` instead.
    // receive() is needed though, to receive the withdrawal ETH from WETH.
    receive() external payable {
        require(msg.sender == WETH, UnexpectedETHSender());
    }

    //-------//
    // Split //
    //-------//

    /// @notice Maximum propAMM legs a planned split may place. The coalesced
    /// Uniswap remainder is exempt — it is the safety net, not a planning
    /// choice — so a split executes at most `MAX_LEGS + 1` legs.
    uint256 public constant MAX_LEGS = 5;

    /// @notice One planned leg. Internal: callers never supply legs, the
    /// router plans them, so this is deliberately absent from `IPropAMMRouter`.
    /// @param venue The venue to route through, or `fallbackSwapRouter`.
    /// @param amountIn The input assigned to this leg.
    /// @param minOut The leg's own floor — the pro-rata share of the quote that
    /// won the ranking. Zero on the Uniswap remainder leg.
    struct Leg {
        address venue;
        uint256 amountIn;
        uint256 minOut;
    }

    /// @inheritdoc IPropAMMRouter
    function isSplitAvailable() external view returns (bool) {
        return whitelistedVenueCount() <= maxSplitVenues;
    }

    /// @dev Bundled `_executeLegs` inputs. A struct rather than positional
    /// parameters: it keeps the function under the stack limit and names the two
    /// distinct recipients so a call site cannot transpose them. `payTo` is
    /// where the proceeds end up — the router itself for the fee variant (which
    /// must hold the gross output to skim from it), and also internally
    /// overridden to `address(this)` whenever `tokenOut` is the ETH sentinel,
    /// since ETH must be unwrapped before it can be forwarded. `swapFor` is the
    /// user the swap is for, used ONLY for `Swapped` events so an indexer
    /// attributing volume by recipient sees the user, not the router.
    struct LegRun {
        address tokenIn; // caller-visible, may be the ETH sentinel
        address tokenIn_; // the resolved ERC-20 the legs sell
        address tokenOut; // caller-visible, may be the ETH sentinel
        address tokenOut_; // the resolved ERC-20 the legs buy
        uint256 totalIn; // amount pulled from the caller; legs must sum to this
        uint256 amountOutMin; // aggregate floor on the total delivered
        address payTo;
        address swapFor;
        uint256 deadline;
    }

    /// @inheritdoc IPropAMMRouter
    function swapSplitV1(
        address tokenIn,
        address tokenOut,
        uint256 amountIn,
        uint256 amountOutMin,
        address recipient,
        uint256 deadline
    ) external payable whenNotPaused nonReentrant returns (uint256 amountOut) {
        require(block.timestamp <= deadline, Expired());
        _validateSplitParams(amountIn);

        address[] memory venueSet = _collectVenues();
        (address tokenIn_, address tokenOut_) = _pullSplitFunds(tokenIn, tokenOut, amountIn);
        Leg[] memory legs = _planSplit(venueSet, tokenIn_, tokenOut_, amountIn);

        amountOut = _executeLegs(
            legs,
            LegRun({
                tokenIn: tokenIn,
                tokenIn_: tokenIn_,
                tokenOut: tokenOut,
                tokenOut_: tokenOut_,
                totalIn: amountIn,
                amountOutMin: amountOutMin,
                payTo: recipient,
                swapFor: recipient,
                deadline: deadline
            })
        );
    }

    /// @inheritdoc IPropAMMRouter
    /// @dev `amountOutMin` is a NET minimum, grossed up by `fee.bps` into
    /// `grossMin` before execution. `_planSplit` sizes legs from `amountIn`
    /// alone and never sees the fee; `grossMin` feeds only `_executeLegs`'s
    /// per-leg floors and aggregate check, so those sit on the gross basis the
    /// legs actually deliver. Legs deliver to the router (`payTo`) so it holds
    /// the gross to skim from; `swapFor` keeps the `Swapped` events
    /// attributed to the real user.
    ///
    /// `_skimAndDisburse` receives the RAW net `amountOutMin`, not the grossed-up
    /// figure — it enforces the minimum against what the recipient actually
    /// received after the fee, matching the other `*WithFeeV1` call sites.
    function swapSplitWithFeeV1(
        address tokenIn,
        address tokenOut,
        uint256 amountIn,
        uint256 amountOutMin,
        address recipient,
        uint256 deadline,
        FrontendFee calldata fee
    ) external payable whenNotPaused nonReentrant returns (uint256 amountOut) {
        FrontendFees._validateFee(fee);
        require(block.timestamp <= deadline, Expired());
        _validateSplitParams(amountIn);

        address[] memory venueSet = _collectVenues();
        uint256 grossMin = FrontendFees._grossUp(amountOutMin, fee.bps);

        (address tokenIn_, address tokenOut_) = _pullSplitFunds(tokenIn, tokenOut, amountIn);
        Leg[] memory legs = _planSplit(venueSet, tokenIn_, tokenOut_, amountIn);

        uint256 deliveredGross = _executeLegs(
            legs,
            LegRun({
                tokenIn: tokenIn,
                tokenIn_: tokenIn_,
                tokenOut: tokenOut,
                tokenOut_: tokenOut_,
                totalIn: amountIn,
                amountOutMin: grossMin,
                payTo: address(this),
                swapFor: recipient,
                deadline: deadline
            })
        );

        amountOut = FrontendFees._skimAndDisburse(tokenOut, deliveredGross, fee, recipient, amountOutMin);
    }

    /// @dev `amountIn` is capped at uint128 because `SplitPlanner` compares
    /// rates by cross-multiplying quoted outputs with fills.
    function _validateSplitParams(uint256 amountIn) internal pure {
        require(amountIn > 0, ZeroAmount());
        require(amountIn <= type(uint128).max, AmountTooLarge(amountIn));
    }

    /// @dev Snapshots the whitelist into memory. Reverts past `maxSplitVenues`
    /// rather than truncating: `EnumerableSet` ordering shifts on removal, so
    /// "the first `maxSplitVenues`" would be nondeterministic across calls.
    function _collectVenues() internal view returns (address[] memory venueSet) {
        uint256 n = whitelistedVenueCount();
        require(n <= maxSplitVenues, TooManyVenues(n));
        venueSet = new address[](n);
        for (uint256 i = 0; i < n; i++) {
            venueSet[i] = whitelistedVenueAt(i);
        }
    }

    /// @dev Pulls `amountIn` from the caller (wrapping ETH when `tokenIn` is the
    /// sentinel) and returns the resolved ERC-20s the swap will sell and buy.
    /// This is where `tokenIn == tokenOut` is rejected — the first point at
    /// which BOTH sentinels are resolved, and deliberately BEFORE the transfer,
    /// since checking it later would spend a full probe phase planning a route
    /// for a pair no venue can fill.
    function _pullSplitFunds(address tokenIn, address tokenOut, uint256 amountIn)
        internal
        returns (address tokenIn_, address tokenOut_)
    {
        tokenIn_ = tokenIn;
        tokenOut_ = tokenOut == ETH_SENTINEL ? WETH : tokenOut;
        require((tokenIn == ETH_SENTINEL ? WETH : tokenIn) != tokenOut_, IdenticalTokens());
        if (tokenIn == ETH_SENTINEL) {
            require(msg.value == amountIn, InvalidValue(amountIn, msg.value));
            IWETH(WETH).deposit{value: msg.value}();
            tokenIn_ = WETH;
        } else {
            require(msg.value == 0, InvalidValue(0, msg.value));
            IERC20(tokenIn).safeTransferFrom(msg.sender, address(this), amountIn);
        }
    }

    /// @dev Runs a list of legs with funds already held by this contract. Legs
    /// naming the fallback router and legs whose venue FAILS are coalesced into
    /// ONE Uniswap V3 swap, floored at the aggregate shortfall against
    /// `amountOutMin`. That floor is best-effort: it is zero whenever the prop
    /// legs that succeeded already clear the minimum. See `swapSplitV1`.
    /// Emits one `Swapped` per executed leg, naming `swapFor`.
    ///
    /// Reverts `SplitAllocationMismatch` before moving any funds if `legs` is
    /// empty or does not sum to `r.totalIn`. Today the caller's `_planSplit`
    /// always emits one leg for the full amount, so this can never fire yet —
    /// it exists because this function, not the planner, is where the
    /// custody guarantee belongs: Task 5 replaces the planner, and a plan bug
    /// there must be caught here rather than silently stranding or overspending
    /// the router's balance.
    function _executeLegs(Leg[] memory legs, LegRun memory r) internal returns (uint256 delivered) {
        // Pre-pass, not accumulated inside the execution loop below: the sum
        // must be validated before any leg moves funds.
        uint256 allocated;
        for (uint256 i = 0; i < legs.length; i++) {
            allocated += legs[i].amountIn;
        }
        require(legs.length > 0, SplitAllocationMismatch(r.totalIn, allocated));
        require(allocated == r.totalIn, SplitAllocationMismatch(r.totalIn, allocated));

        address recipient_ = r.tokenOut == ETH_SENTINEL ? address(this) : r.payTo;
        // Cached: the loop body makes an external call, so the optimizer cannot
        // hold this across iterations and would re-SLOAD it once per leg.
        address fb = fallbackSwapRouter;
        uint256 fbAmount = 0;
        for (uint256 i = 0; i < legs.length; i++) {
            if (legs[i].venue == fb) {
                fbAmount += legs[i].amountIn;
                continue;
            }
            uint256 prevBal = IERC20(r.tokenOut_).balanceOf(recipient_);
            try this._dispatchVenue(
                legs[i].venue,
                r.tokenIn_,
                r.tokenOut_,
                legs[i].amountIn,
                legs[i].minOut,
                // Paid from this contract's balance: the whole input was pulled
                // before the quote phase, which R1 brackets holding it.
                address(this),
                recipient_,
                r.deadline,
                prevBal
            ) returns (
                uint256 legOut
            ) {
                delivered += legOut;
                _emitSwapped(legs[i].venue, r.tokenIn, r.tokenOut, legs[i].amountIn, legOut, r.swapFor);
            } catch {
                fbAmount += legs[i].amountIn;
            }
        }

        if (fbAmount > 0) {
            uint256 uniMin = delivered >= r.amountOutMin ? 0 : r.amountOutMin - delivered;
            uint256 prevBal = IERC20(r.tokenOut_).balanceOf(recipient_);
            UniV3Router.swapExactIn(
                r.tokenIn_, r.tokenOut_, resolvedFee(r.tokenIn_, r.tokenOut_), fbAmount, uniMin, recipient_, fb
            );
            uint256 fbOut = IERC20(r.tokenOut_).balanceOf(recipient_) - prevBal;
            require(fbOut >= uniMin, InsufficientOutput(uniMin, fbOut));
            delivered += fbOut;
            _emitSwapped(fb, r.tokenIn, r.tokenOut, fbAmount, fbOut, r.swapFor);
        }

        require(delivered >= r.amountOutMin, InsufficientOutput(r.amountOutMin, delivered));

        if (r.tokenOut == ETH_SENTINEL) {
            // Unwrapped to `payTo`, not `swapFor`: the fee variant must receive
            // the gross itself before disbursing.
            _sendWrappedETH(r.payTo, delivered);
        }
    }

    /// @dev Quote phase + planning, bracketed by the R1 balance invariant.
    ///
    /// Quotes run while this contract holds the pulled `amountIn`, because
    /// pricing some venues requires it (Kipseli's quote is a simulated swap that
    /// pulls from the router's own balance). So the balance is snapshotted after
    /// the pull and required not to have FALLEN by the end of planning: any
    /// venue quote that net-consumes in-flight user funds reverts the call.
    ///
    /// The check is DIRECTIONAL. An increase is tolerated: the invariant exists
    /// to catch the router LOSING user funds, and a venue that pushes tokens in
    /// has taken nothing. Rejecting a donation would hand any single whitelisted
    /// venue a denial of service over every caller's split — including splits
    /// that never touched it — for the price of one wei, and would make the path
    /// incompatible with a rebasing or reflection `tokenIn`. Anything arriving
    /// this way is inert: legs are sized from `amountIn`, never from the balance,
    /// so it is stranded rather than swapped, and `rescueTokens` recovers it.
    ///
    /// Compared against the snapshot rather than `>= amountIn` because
    /// pre-existing router dust would mask a theft of the same size against an
    /// absolute floor — dust is already inside `snap`, so a theft of any size
    /// still shows as a fall below it.
    ///
    /// The check sits AFTER `_waterfall`, not after `_gatherCandidates`, so it
    /// covers EVERY quote taken while the funds are held, including the Uniswap
    /// reference quotes. Those are admin config rather than caller input, so that
    /// is defence in depth — but a bracket that stops short of some of the quotes
    /// it claims to cover is worse than no claim at all.
    function _planSplit(address[] memory venueSet, address tokenIn_, address tokenOut_, uint256 amountIn)
        internal
        returns (Leg[] memory legs)
    {
        uint256 snap = IERC20(tokenIn_).balanceOf(address(this));

        SplitPlanner.Candidate[] memory cands = _gatherCandidates(venueSet, tokenIn_, tokenOut_, amountIn);
        SplitPlanner.sortByRateDesc(cands);
        legs = _waterfall(cands, tokenIn_, tokenOut_, amountIn);

        require(IERC20(tokenIn_).balanceOf(address(this)) >= snap, QuoteBalanceInvariantViolated());
    }

    /// @dev A single venue quote that reports failure as zero instead of
    /// reverting. Routed through `this.quoteVenueV1` so the try/catch has an
    /// external call boundary and every venue type is priced by the same code
    /// as production quoting. Safe under `nonReentrant` because `quoteVenueV1`
    /// carries no guard.
    function _tryQuote(address venue, address tokenIn_, address tokenOut_, uint256 amount)
        internal
        returns (uint256 out)
    {
        try this.quoteVenueV1(venue, tokenIn_, tokenOut_, amount) returns (uint256 amountOut_, address) {
            out = amountOut_;
        } catch {
            out = 0;
        }
    }

    /// @dev Puts the decode of `IPropAMMFillable.quoteFillable`'s returndata
    /// inside a frame `_probeVenue`'s `try/catch` can absorb. Solidity's
    /// `try/catch` only catches a revert INSIDE the callee; when the callee's
    /// call itself succeeds but returns data that doesn't fit the expected
    /// `(uint256, uint256)` shape, the ABI decode happens in the CALLER's own
    /// frame and is NOT caught by that `try/catch`. A venue whose
    /// `supportsInterface` truthfully answers `true` but whose
    /// `quoteFillable` returns malformed data on success — e.g. a proxy whose
    /// implementation was swapped or unset, which returns empty data
    /// successfully — would otherwise revert `_probeVenue` with nothing
    /// between there and `swapSplitV1`/`swapSplitWithFeeV1` to catch it,
    /// bricking the split for every caller until governance de-lists it.
    /// Exists for exactly the reason `_tryQuote` does for the blind-probe
    /// path; the discard policy (`fillable > amountIn`) stays in
    /// `_probeVenue`'s `try` arm, not here — this wrapper only relays the
    /// venue's raw return, it does not decide candidate policy.
    function _quoteFillableUnchecked(address venue, address tokenIn_, address tokenOut_, uint256 amountIn)
        external
        returns (uint256 fillable, uint256 amountOut_)
    {
        require(msg.sender == address(this), OnlySelf());
        return IPropAMMFillable(venue).quoteFillable(tokenIn_, tokenOut_, amountIn);
    }

    /// @dev Two-point probe for one venue at `p = amountIn` and `p/2`.
    /// Failure legend: a reverting, zero, or oversized quote at a point is a
    /// dead point; both dead → no candidate; one alive → that point; both alive
    /// and EQUAL → saturated at both, resolved in Task 6; otherwise the τ-band
    /// test picks full vs half.
    ///
    /// Membership is checked HERE rather than relying on `quoteVenueV1`'s gate,
    /// because Task 7's extension branch calls the venue directly. Under the
    /// current call graph this is defense-in-depth, not the primary gate: the
    /// only caller (`_gatherCandidates`, fed by `_collectVenues`) already
    /// builds its venue set by reading the whitelist `EnumerableSet` directly,
    /// so a non-member can never reach this function today. The check stays so
    /// that if `_probeVenue` is ever called with a caller-influenced address —
    /// e.g. a future direct-call path — it cannot execute arbitrary code while
    /// holding the pulled funds. Do not delete it as dead code.
    function _probeVenue(address venue, address tokenIn_, address tokenOut_, uint256 amountIn)
        internal
        returns (uint256 fill, uint256 out)
    {
        // Defense-in-depth, not today's enforcement point — see the function
        // comment above.
        if (!_isVenue(venue)) return (0, 0);

        if (ERC165Checker.supportsInterface(venue, type(IPropAMMFillable).interfaceId)) {
            try this._quoteFillableUnchecked(venue, tokenIn_, tokenOut_, amountIn) returns (
                uint256 fillable, uint256 amountOut_
            ) {
                // A venue reporting more than it was offered has broken this
                // interface's `fillableAmountIn <= amountIn` requirement.
                // Clamping the fill while keeping `amountOut_` — quoted for the
                // LARGER size — would read its rate as `amountOut_ / amountIn`,
                // inflated by exactly the over-report, letting it sweep the
                // ranking and starve honest venues before failing its own leg.
                // A venue that breaks the requirement has told us its quote
                // means nothing, so the candidate is discarded, not rescaled.
                if (fillable > amountIn) return (0, 0);
                return (fillable, amountOut_);
            } catch {
                return (0, 0);
            }
        }

        // An out-of-range quote is discarded HERE, before use: it feeds
        // `isSaturated`, whose `out * BPS` would overflow and revert the whole
        // split — a griefing vector any single whitelisted venue could aim at
        // every other caller's split, including ones it is not part of.
        uint256 p = amountIn;
        uint256 outFull = _tryQuote(venue, tokenIn_, tokenOut_, p);
        if (outFull > type(uint128).max) outFull = 0;
        uint256 half = p / 2;
        if (half == 0) return (p, outFull);
        uint256 outHalf = _tryQuote(venue, tokenIn_, tokenOut_, half);
        if (outHalf > type(uint128).max) outHalf = 0;

        if (outFull == 0 && outHalf == 0) return (0, 0);
        if (outFull == 0) return (half, outHalf);
        if (outHalf == 0) return (p, outFull);
        if (outFull == outHalf) return _probeDownToFillable(venue, tokenIn_, tokenOut_, half, outFull);
        if (SplitPlanner.isSaturated(outFull, outHalf)) return (half, outHalf);
        return (p, outFull);
    }

    /// @dev Resolves a venue that quoted the SAME output at both probe points.
    /// A flat quote across `[half, p]` means capacity lies below `half`, so
    /// neither point is a usable leg size: a saturating venue ACCEPTS an
    /// oversized input, delivers only its ceiling and keeps the difference.
    /// `proRataMin` cannot catch that — the leg's floor would be derived from
    /// the very quote that is flat.
    ///
    /// So halve down looking for a size that quotes STRICTLY below the ceiling.
    /// Such a size is provably under capacity, which makes it a size the venue
    /// fills in full. If the budget runs out the venue gets no candidate at all
    /// — deliberately conservative: it forgoes an attractive-looking quote in
    /// exchange for never handing a venue input it will not fill.
    function _probeDownToFillable(address venue, address tokenIn_, address tokenOut_, uint256 from, uint256 ceiling)
        internal
        returns (uint256 fill, uint256 out)
    {
        uint256 size = from;
        for (uint256 i = 0; i < SplitPlanner.MAX_SATURATION_STEPS; i++) {
            size /= 2;
            if (size == 0) return (0, 0);
            uint256 outAt = _tryQuote(venue, tokenIn_, tokenOut_, size);
            if (outAt == 0 || outAt > type(uint128).max) return (0, 0);
            if (outAt < ceiling) return (size, outAt);
        }
        return (0, 0);
    }

    /// @dev One candidate per venue, deduped. Dead venues and absurd quotes
    /// yield no candidate rather than reverting the split.
    function _gatherCandidates(address[] memory venueSet, address tokenIn_, address tokenOut_, uint256 amountIn)
        internal
        returns (SplitPlanner.Candidate[] memory cands)
    {
        SplitPlanner.Candidate[] memory tmp = new SplitPlanner.Candidate[](venueSet.length);
        uint256 count = 0;
        for (uint256 i = 0; i < venueSet.length; i++) {
            bool dup = false;
            for (uint256 j = 0; j < i; j++) {
                if (venueSet[j] == venueSet[i]) {
                    dup = true;
                    break;
                }
            }
            if (dup) continue;

            // If an admin ever whitelists the fallback address itself, it must
            // not become a candidate: `_waterfall` quotes it at the much
            // smaller `refSize` as the REFERENCE, so a full-size probe of the
            // same venue is essentially always "contested" against its own
            // reference and, once ranked, triggers the one-shot refinement's
            // `break` — silently truncating every candidate ranked below it.
            if (venueSet[i] == fallbackSwapRouter) continue;

            (uint256 fill, uint256 out) = _probeVenue(venueSet[i], tokenIn_, tokenOut_, amountIn);
            // NOT redundant with the clamps inside `_probeVenue`: those sit on
            // the BLIND-probe path only (after `outFull`, after `outHalf`, and
            // inside `_probeDownToFillable`). The `IPropAMMFillable` EXTENSION
            // branch returns `amountOut_` completely unclamped — it only
            // checks `fillable > amountIn` — so for an extension venue, this
            // filter is the ONLY bound on a venue-supplied `out`. Removing it
            // lets a venue reporting `type(uint256).max` reach
            // `SplitPlanner.betterThan`, where `a.out * b.fill` overflow-reverts
            // the whole split.
            if (fill == 0 || out == 0 || out > type(uint128).max) continue;
            tmp[count++] = SplitPlanner.Candidate({venue: venueSet[i], fill: fill, out: out});
        }
        cands = new SplitPlanner.Candidate[](count);
        for (uint256 i = 0; i < count; i++) {
            cands[i] = tmp[i];
        }
    }

    /// @dev Assigns up to `MAX_LEGS` prop legs in rate order, gated by a Uniswap
    /// reference rate quoted ONCE at the residual lower bound. QuoterV2 gas grows
    /// steeply with size (96k → 2.6M at 10M USDC), which is why it is quoted once
    /// rather than per candidate.
    ///
    /// The `amountIn/100` floor on the reference size is best-effort: it stops a
    /// dust residual from rounding the reference rate to zero for a normal-sized
    /// order. For an `amountIn` under 100 wei the floor itself rounds to zero, so
    /// `refSize` is bumped to 1 wei instead. What that 1-wei quote returns is
    /// venue- and decimals-dependent, and either extreme is possible: it can come
    /// back zero (disabling the cutoff and letting every candidate through), or,
    /// for a token-decimals mismatch (e.g. a 6-decimal `tokenIn` against an
    /// 18-decimal `tokenOut`), an inflated unit rate that contests every
    /// candidate instead. Either outcome is benign — the economics of a
    /// sub-100-wei order are nil, each leg still carries its own pro-rata
    /// `minOut`, and the aggregate `amountOutMin` still gates the swap.
    ///
    /// On the FIRST contested candidate the reference is refined ONCE, at the true
    /// prospective remainder — but only when that re-quote is itself usable (see
    /// the adoption guard below); a failed or out-of-range re-quote leaves the
    /// original, already-contesting reference in place rather than discarding a
    /// working verdict. Uniswap's unit rate degrades with size, so refining
    /// USUALLY loosens the cutoff — the refined size is normally larger than the
    /// `amountIn/100` floor, so it can admit a candidate that only looked bad
    /// against the under-sized floor and can never reject a better one. This is
    /// not a universal guarantee: if earlier legs already placed more than 99% of
    /// `amountIn`, the true remainder can be SMALLER than the floor reference,
    /// tightening rather than loosening the bar. That is harmless — a candidate
    /// contested against the larger, easier floor reference is still contested
    /// against the smaller, tougher one, so the loop breaks exactly as it would
    /// without refinement. Candidates after the refinement are compared against
    /// whichever reference size the refinement settled on.
    function _waterfall(SplitPlanner.Candidate[] memory cands, address tokenIn_, address tokenOut_, uint256 amountIn)
        internal
        returns (Leg[] memory legs)
    {
        // Cached once: `_tryQuote` is an external call, so the optimizer cannot
        // hold this across the reference quotes or the candidate loop.
        address fb = fallbackSwapRouter;
        if (cands.length == 0) {
            legs = new Leg[](1);
            legs[0] = Leg({venue: fb, amountIn: amountIn, minOut: 0});
            return legs;
        }

        // Only the fills the waterfall can actually place may be subtracted:
        // `cands` is sorted by descending rate, so the first `MAX_LEGS` of them
        // are exactly the ones it would take. Subtracting all of them instead
        // understates the residual and drops `refSize` onto the floor, where a
        // concave pool's unit rate is near-perfect — which overstates Uniswap
        // and contests the first genuinely-better candidate.
        uint256 placeable = cands.length < MAX_LEGS ? cands.length : MAX_LEGS;
        uint256 residualLb = amountIn;
        for (uint256 i = 0; i < placeable; i++) {
            residualLb = cands[i].fill >= residualLb ? 0 : residualLb - cands[i].fill;
        }
        uint256 refSize = residualLb > amountIn / 100 ? residualLb : amountIn / 100;
        if (refSize == 0) refSize = 1;
        uint256 refOut = _tryQuote(fb, tokenIn_, tokenOut_, refSize);
        // Clamped like the probe quotes so `refOut * fill` below is provably in
        // range. The quoter is trusted admin config, so this is hygiene: a zero
        // reference is already the "cannot price the fallback" path, which lets
        // every candidate through the cutoff.
        if (refOut > type(uint128).max) refOut = 0;

        Leg[] memory tmp = new Leg[](cands.length + 1);
        uint256 legCount = 0;
        uint256 remaining = amountIn;
        bool refined = false;

        for (uint256 i = 0; i < cands.length && remaining > 0 && legCount < MAX_LEGS; i++) {
            // contested: rate_v <= uniRate  <=>  out * refSize <= refOut * fill
            if (cands[i].out * refSize <= refOut * cands[i].fill) {
                if (refined) break;
                refined = true;
                // Adopt the refined pair ONLY when it is itself usable. A failed
                // (reverting) or out-of-range re-quote must NOT overwrite a
                // working reference that had already rejected this candidate —
                // doing so would zero `refOut`, make the recheck below vacuously
                // false, and admit the very candidate the working reference just
                // rejected (and every later one, since `refOut` would stay zero
                // for the rest of the loop). Keeping the old reference instead
                // means the recheck repeats the same comparison that got us
                // here, so the candidate is rejected exactly as it would be
                // without a refinement attempt at all.
                uint256 newOut = _tryQuote(fb, tokenIn_, tokenOut_, remaining);
                if (newOut != 0 && newOut <= type(uint128).max) {
                    refSize = remaining;
                    refOut = newOut;
                }
                if (cands[i].out * refSize <= refOut * cands[i].fill) break;
            }
            uint256 leg = cands[i].fill >= remaining ? remaining : cands[i].fill;
            tmp[legCount++] = Leg({
                venue: cands[i].venue, amountIn: leg, minOut: SplitPlanner.proRataMin(cands[i].out, cands[i].fill, leg)
            });
            remaining -= leg;
        }

        if (remaining > 0) {
            tmp[legCount++] = Leg({venue: fb, amountIn: remaining, minOut: 0});
        }

        legs = new Leg[](legCount);
        for (uint256 i = 0; i < legCount; i++) {
            legs[i] = tmp[i];
        }
    }

    //-------//
    // Quote //
    //-------//

    /// @inheritdoc IPropAMMRouter
    /// @dev Delegates to `_pickBestVenue` (which compares the proprietary AMMs
    /// and fallback) and reverts `NoQuotesAvailable` if nothing could be priced.
    function quoteV1(address tokenIn, address tokenOut, uint256 amount)
        public
        returns (uint256 bestQuote, address venue)
    {
        (bestQuote, venue) = _pickBestVenue(tokenIn, tokenOut, amount);
        require(bestQuote > 0, NoQuotesAvailable());
    }

    /// @inheritdoc IPropAMMRouter
    /// @dev Gates on `_isVenue` (a whitelisted propAMM or the fallback),
    /// reverting `UnknownVenue` otherwise.
    function quoteVenueV1(address venue, address tokenIn, address tokenOut, uint256 amount)
        public
        returns (uint256 amountOut, address quotedVenue)
    {
        require(_isVenue(venue), UnknownVenue());
        quotedVenue = venue;
        amountOut = _quoteVenue(venue, tokenIn, tokenOut, amount);
    }

    /// @notice Quotes `venue` without the `_isVenue` whitelist gate. Self-only.
    /// @param venue The venue to quote (trusted to be a whitelisted propAMM or
    /// the fallback by the self-caller).
    /// @param tokenIn The address of the token being sold.
    /// @param tokenOut The address of the token being bought.
    /// @param amount The exact amount of `tokenIn` to quote against.
    /// @return amountOut The amount of `tokenOut` the venue would produce.
    function _quoteVenueUnchecked(address venue, address tokenIn, address tokenOut, uint256 amount)
        external
        returns (uint256 amountOut)
    {
        require(msg.sender == address(this), OnlySelf());
        amountOut = _quoteVenue(venue, tokenIn, tokenOut, amount);
    }

    /// @dev Shared quote body for `quoteVenueV1` (whitelist-gated) and
    /// `_quoteVenueUnchecked` (self-only). Resolves the ETH sentinel to WETH and
    /// dispatches to the fallback quoter or the common `IPropAMM` interface.
    function _quoteVenue(address venue, address tokenIn, address tokenOut, uint256 amount)
        private
        returns (uint256 amountOut)
    {
        if (tokenIn == ETH_SENTINEL) {
            tokenIn = WETH;
        }
        if (tokenOut == ETH_SENTINEL) {
            tokenOut = WETH;
        }

        if (venue == fallbackSwapRouter) {
            amountOut =
                UniV3Router.quoteExactIn(tokenIn, tokenOut, resolvedFee(tokenIn, tokenOut), amount, fallbackQuoter);
        } else {
            amountOut = IPropAMM(venue).quote(tokenIn, tokenOut, amount);
        }
    }

    /// @inheritdoc IPropAMMRouter
    /// @dev Delegates to `_pickBestVenueFrom`, considering ONLY `venues`. Venues
    /// that revert while quoting — including non-whitelisted addresses, which
    /// `quoteVenueV1` rejects with `UnknownVenue` — are skipped, not surfaced.
    /// When none of `venues` can be priced, it reverts `NoQuotesAvailable`.
    function quoteSelectedVenuesV1(address[] calldata venues, address tokenIn, address tokenOut, uint256 amountIn)
        public
        returns (uint256 bestAmountOut, address bestVenue)
    {
        (bestAmountOut, bestVenue) = _pickBestVenueFrom(venues, tokenIn, tokenOut, amountIn);
        if (bestVenue == address(0)) {
            revert NoQuotesAvailable();
        }
    }

    /// @notice Finds the venue offering the best `tokenOut` for `amount` of
    /// `tokenIn` across the whitelisted propAMMs and the fallback.
    /// @dev Iterates the live venue whitelist (`_whitelistedVenues`), so venues
    /// added or removed via `addVenue` / `removeVenue` are reflected without a
    /// contract upgrade.
    /// Each venue is queried in its own `try/catch` so a reverting venue —
    /// including one listed ahead of its interface — is simply skipped. Returns
    /// `(0, fallbackSwapRouter)` when nothing can be priced — callers that need a
    /// hard failure (e.g. `quoteV1`) check the zero quote; `swapV1` instead lets
    /// `_coreSwap` route the `fallbackSwapRouter` to the fallback. The returned
    /// `venue` is either a whitelisted propAMM or `fallbackSwapRouter`.
    /// @param tokenIn The address of the token being sold.
    /// @param tokenOut The address of the token being bought.
    /// @param amount The exact amount of `tokenIn` to quote against.
    /// @return bestQuote The best `tokenOut` amount found across all venues.
    /// @return venue The venue that produced `bestQuote`.
    function _pickBestVenue(address tokenIn, address tokenOut, uint256 amount)
        internal
        returns (uint256 bestQuote, address venue)
    {
        (bestQuote, venue) = _pickBestPropAMM(tokenIn, tokenOut, amount);

        address fallbackRouter = fallbackSwapRouter;
        if (venue == address(0)) {
            venue = fallbackRouter;
        }
        try this._quoteVenueUnchecked(fallbackRouter, tokenIn, tokenOut, amount) returns (uint256 amountOut) {
            if (amountOut > bestQuote) {
                bestQuote = amountOut;
                venue = fallbackRouter;
            }
        } catch {}
    }

    /// @notice Finds the whitelisted propAMM offering the best `tokenOut` for
    /// `amount` of `tokenIn`.
    /// @dev Iterates the live venue whitelist (`_whitelistedVenues`), so venues
    /// added or removed via `addVenue` / `removeVenue` are reflected without a
    /// contract upgrade. Each venue is queried in its own `try/catch` so a reverting
    /// venue — including one listed ahead of its interface — is simply skipped.
    /// Does NOT consider the Uniswap fallback: returns `(0, address(0))` when no
    /// whitelisted propAMM can be priced, so the swap entrypoints route straight to
    /// the fallback without paying for an on-chain Uniswap quote. `quoteV1` layers
    /// the fallback on via `_pickBestVenue`.
    /// @param tokenIn The address of the token being sold.
    /// @param tokenOut The address of the token being bought.
    /// @param amount The exact amount of `tokenIn` to quote against.
    /// @return bestQuote The best `tokenOut` amount across the propAMMs, or 0.
    /// @return venue The propAMM that produced `bestQuote`, or `address(0)` if none.
    function _pickBestPropAMM(address tokenIn, address tokenOut, uint256 amount)
        internal
        returns (uint256 bestQuote, address venue)
    {
        uint256 venueCount = whitelistedVenueCount();
        for (uint256 i = 0; i < venueCount; i++) {
            address candidate = whitelistedVenueAt(i);
            try this._quoteVenueUnchecked(candidate, tokenIn, tokenOut, amount) returns (uint256 amountOut) {
                if (amountOut > bestQuote) {
                    bestQuote = amountOut;
                    venue = candidate;
                }
            } catch {}
        }
    }

    /// @notice Finds the venue offering the best `tokenOut` for `amount` of
    /// `tokenIn` among a caller-supplied set of venues.
    /// @dev Quotes ONLY the provided `venues` (each via `this.quoteVenueV1`
    /// in its own `try/catch`), so a venue that reverts — including a
    /// non-whitelisted address, which `quoteVenueV1` rejects with
    /// `UnknownVenue` — is simply skipped. Unlike `_pickBestVenue`, it does NOT seed or
    /// auto-include the Uniswap fallback: the returned `venue` is `address(0)`
    /// when none of the supplied venues can be priced. The Uniswap fallback
    /// still applies at execution time via `_coreSwap` (the transparent safety
    /// net); it is just not a selection candidate here unless the caller lists
    /// the `fallbackSwapRouter` address explicitly.
    /// @param venues The venues to consider — a subset the caller chose.
    /// @param tokenIn The address of the token being sold.
    /// @param tokenOut The address of the token being bought.
    /// @param amount The exact amount of `tokenIn` to quote against.
    /// @return bestQuote The best `tokenOut` amount found across `venues`, or 0.
    /// @return venue The venue that produced `bestQuote`, or `address(0)` if none.
    function _pickBestVenueFrom(address[] calldata venues, address tokenIn, address tokenOut, uint256 amount)
        internal
        returns (uint256 bestQuote, address venue)
    {
        for (uint256 i = 0; i < venues.length; i++) {
            try this.quoteVenueV1(venues[i], tokenIn, tokenOut, amount) returns (
                uint256 amountOut, address _quotedVenue
            ) {
                if (amountOut > bestQuote) {
                    bestQuote = amountOut;
                    venue = venues[i];
                }
            } catch {}
        }
    }

    //---------------------//
    // Fallback Management //
    //---------------------//

    /// @notice Repoints the address used by the fallback route.
    /// @dev Access-controlled via the AccessManager authority. Lets a new SwapRouter deployment be adopted without a
    /// contract upgrade. Reverts `ZeroAddress` if zero — this address also
    /// identifies the fallback venue (`_isVenue`, `_pickBestVenue`, `_coreSwap`),
    /// so a zero value would corrupt venue identity. Note that `executedVenue`
    /// values observed off-chain are only meaningful relative to the router's
    /// configuration at the time of the swap.
    /// @param newRouter Address of thew new router.
    function setFallbackSwapRouter(address newRouter) external restricted {
        require(newRouter != address(0), ZeroAddress());
        emit FallbackSwapRouterUpdated(fallbackSwapRouter, newRouter);
        fallbackSwapRouter = newRouter;
    }

    /// @notice Repoints the fallback quoter used to price the fallback route.
    /// @dev Access-controlled via the AccessManager authority. Reverts `ZeroAddress` if zero.
    /// @param newQuoter Address of the new fallback quoter.
    function setFallbackQuoter(address newQuoter) external restricted {
        require(newQuoter != address(0), ZeroAddress());
        emit FallbackQuoterUpdated(fallbackQuoter, newQuoter);
        fallbackQuoter = newQuoter;
    }

    /// @notice Sets the fallback fee used by the fallback route.
    /// @dev Access-controlled via the AccessManager authority. Lets the deepest pool for the traded pairs be selected
    /// without a contract upgrade.
    /// @param fee in hundredths of a bip (e.g. `3000` for 0.30%).
    function setFallbackFee(uint24 fee) external restricted {
        require(fee != 0 && fee < 1_000_000, InvalidFallbackFee(fee));
        emit FallbackFeeUpdated(fallbackFee, fee);
        fallbackFee = fee;
    }

    /// @dev Canonical key for a token pair, order-independent. Uniswap V3 pools
    /// are symmetric (one pool, `token0 < token1`, serves both directions), so
    /// {A,B} and {B,A} share one entry.
    function _pairKey(address tokenA, address tokenB) private pure returns (bytes32) {
        (address a, address b) = tokenA < tokenB ? (tokenA, tokenB) : (tokenB, tokenA);
        return keccak256(abi.encodePacked(a, b));
    }

    /// @notice Returns the raw per-pair fee override for a pair (0 if unset).
    /// @param tokenA One token of the pair.
    /// @param tokenB The other token of the pair.
    function getPairFee(address tokenA, address tokenB) external view returns (uint24) {
        return _pairFee[_pairKey(tokenA, tokenB)];
    }

    /// @notice Returns the effective Uniswap V3 fallback tier the router will use
    /// for a pair: the per-pair override if set, otherwise the global `fallbackFee`.
    /// @param tokenIn The token being sold.
    /// @param tokenOut The token being bought.
    function resolvedFee(address tokenIn, address tokenOut) public view returns (uint24 fee) {
        fee = _pairFee[_pairKey(tokenIn, tokenOut)];
        if (fee == 0) fee = fallbackFee;
    }

    /// @notice Sets (or clears) the Uniswap V3 fallback fee tier for a specific pair.
    /// @dev Access-controlled via the AccessManager authority. Order-independent. Pass `fee == 0` to clear the override and
    /// revert the pair to the global `fallbackFee`. A tier with no pool simply makes
    /// the fallback quote revert and be skipped for that pair — it does not corrupt
    /// state.
    /// @param tokenA One token of the pair.
    /// @param tokenB The other token of the pair.
    /// @param fee Fee tier in hundredths of a bip (e.g. `100` for 0.01%), or 0 to clear.
    function setPairFee(address tokenA, address tokenB, uint24 fee) external restricted {
        _setPairFee(tokenA, tokenB, fee);
    }

    /// @notice Sets (or clears) per-pair fallback fees for several pairs in one call.
    /// @dev Access-controlled via the AccessManager authority. The three arrays are zipped index-wise and must be equal
    /// length. Each entry follows the same rules as `setPairFee` (0 clears) and emits
    /// its own `PairFeeUpdated`.
    /// @param tokenA Array whose i-th element is one token of pair `i`.
    /// @param tokenB Array whose i-th element is the other token of pair `i`.
    /// @param fees Array whose i-th element is the tier for pair `i`, or 0 to clear.
    function setPairFees(address[] calldata tokenA, address[] calldata tokenB, uint24[] calldata fees)
        external
        restricted
    {
        require(tokenA.length == tokenB.length && tokenB.length == fees.length, ArrayLengthMismatch());
        for (uint256 i = 0; i < fees.length; i++) {
            _setPairFee(tokenA[i], tokenB[i], fees[i]);
        }
    }

    /// @dev Shared validate-emit-store for both setters. Mirrors `setFallbackFee`'s
    /// upper bound and reuses `InvalidFallbackFee`, but allows 0 (the "unset"
    /// sentinel that clears the override).
    function _setPairFee(address tokenA, address tokenB, uint24 fee) private {
        require(fee < 1_000_000, InvalidFallbackFee(fee)); // 0 allowed = clear
        bytes32 key = _pairKey(tokenA, tokenB);
        emit PairFeeUpdated(tokenA, tokenB, _pairFee[key], fee);
        _pairFee[key] = fee;
    }

    //------------------//
    // Split Management //
    //------------------//

    /// @notice Sets `maxSplitVenues`, the largest whitelist `swapSplitV1` /
    /// `swapSplitWithFeeV1` will plan over.
    /// @dev Access-controlled via the AccessManager authority. Lets the split
    /// keep up with a growing whitelist without a contract upgrade; planning gas
    /// grows with the whitelist (two probes per venue plus an insertion sort), so
    /// raise it deliberately. Lowering it below `whitelistedVenueCount()` makes
    /// both split entrypoints revert `TooManyVenues` and `isSplitAvailable()`
    /// return false; no other entrypoint is affected.
    ///
    /// `0` is allowed, as a split-only off switch: while any venue is listed,
    /// both split entrypoints revert `TooManyVenues`. With an EMPTY whitelist a
    /// split still runs and routes the whole order through Uniswap V3, exactly as
    /// it does under any cap. This setter sits behind a delayed role, so `0` is a
    /// deliberate way to retire the split, not an emergency brake — `pause()` is
    /// the instant one.
    /// @param newMax The new cap on the whitelist size the split will plan over.
    function setMaxSplitVenues(uint256 newMax) external restricted {
        _setMaxSplitVenues(newMax);
    }

    /// @dev Shared emit-store behind `setMaxSplitVenues`, `initialize` and
    /// `initializeV3`, so an indexer sees the initial value as
    /// `MaxSplitVenuesUpdated(0, 20)` exactly as if it had been set by hand.
    function _setMaxSplitVenues(uint256 newMax) private {
        emit MaxSplitVenuesUpdated(maxSplitVenues, newMax);
        maxSplitVenues = newMax;
    }

    //----------------------//
    // Whitelist Management //
    //----------------------//

    /// @notice Adds a propAMM venue to the whitelist, allowing the router to route
    /// (and quote) through it — including as an auto-selection candidate in
    /// `swapV1` / `quoteV1`, which iterate the whitelist.
    /// @dev Access-controlled via the AccessManager authority. Reverts `ZeroAddress` if `venue` is zero, or
    /// `VenueAlreadyWhitelisted` if it is already listed. A venue is expected
    /// to implement the common `IPropAMM` interface. Listing an address that does
    /// not (an EOA, the wrong contract, a not-yet-deployed adapter) is not a
    /// foot-gun: its `quote`/`swap` calls revert, so it is skipped by selection
    /// and, on an explicit swap, the reverting `_dispatchVenue` rolls back and the
    /// Uniswap fallback engages — no funds are stranded.
    ///
    /// Listing past `maxSplitVenues` disables `swapSplitV1` / `swapSplitWithFeeV1`
    /// entirely (they start reverting `TooManyVenues`) without affecting this or any
    /// other venue's use in `swapV1` / `quoteV1`. Check `isSplitAvailable()` first if
    /// splitting should stay available, or raise the cap with `setMaxSplitVenues`.
    /// @param venue The venue address to whitelist.
    function addVenue(address venue) external restricted {
        _addVenue(venue);
    }

    /// @dev Whitelist-insertion core behind the public `addVenue`. Reverts
    /// `ZeroAddress` if `venue` is zero and `VenueAlreadyWhitelisted` if it is
    /// already listed; emits `VenueWhitelisted` on success.
    function _addVenue(address venue) private {
        require(venue != address(0), ZeroAddress());
        bool added = _whitelistedVenues.add(venue);

        if (added) {
            emit VenueWhitelisted(venue);
        } else {
            revert VenueAlreadyWhitelisted(venue);
        }
    }

    /// @notice Removes a propAMM venue from the whitelist, after which the router
    /// will neither quote nor route through it on any path.
    /// @dev Access-controlled via the AccessManager authority. Reverts `VenueNotWhitelisted` if `venue` is not listed.
    /// Does not affect the Uniswap fallback, which remains the always-available
    /// safety net.
    /// @param venue The venue address to de-list.
    function removeVenue(address venue) external restricted {
        require(_whitelistedVenues.remove(venue), VenueNotWhitelisted(venue));
        emit VenueRemoved(venue);
    }

    /// @notice Returns whether `venue` is a venue a caller may name explicitly in
    /// `quoteVenueV1` / `swapViaVenueV1`: a whitelisted propAMM, or the Uniswap
    /// fallback (which is always accepted, independent of the whitelist).
    function _isVenue(address venue) private view returns (bool) {
        return isWhitelistedVenue(venue) || venue == fallbackSwapRouter;
    }

    /// @notice Returns whether `venue` is a whitelisted propAMM.
    /// @dev Reflects only the propAMM whitelist. The Uniswap fallback
    /// (`fallbackSwapRouter`) is usable as a venue without being whitelisted, so
    /// this returns false for it — use it to inspect the propAMM set specifically.
    /// @param venue The address to check.
    function isWhitelistedVenue(address venue) public view returns (bool) {
        return _whitelistedVenues.contains(venue);
    }

    /// @notice Returns every whitelisted propAMM venue.
    /// @dev Excludes the Uniswap fallback (not a set member). Order is not
    /// guaranteed — `removeVenue` swap-and-pops, so positions shift. Intended for
    /// off-chain reads / `eth_call`; the set is access-controlled and small, but
    /// avoid calling this from another contract on a hot path.
    /// @return The list of whitelisted venue addresses.
    function getWhitelistedVenues() external view returns (address[] memory) {
        return _whitelistedVenues.values();
    }

    /// @notice Returns the number of whitelisted propAMM venues.
    /// @dev Pair with `whitelistedVenueAt` to enumerate on-chain without
    /// materializing the whole array.
    function whitelistedVenueCount() public view returns (uint256) {
        return _whitelistedVenues.length();
    }

    /// @notice Returns the whitelisted venue at `index`.
    /// @dev Reverts if `index >= whitelistedVenueCount()`. Order is not stable
    /// across `removeVenue` calls (swap-and-pop), so treat indices as ephemeral.
    /// @param index Position in `[0, whitelistedVenueCount())`.
    function whitelistedVenueAt(uint256 index) public view returns (address) {
        return _whitelistedVenues.at(index);
    }

    //---------------------//
    // Contract Management //
    //---------------------//

    /// @notice Rescues ERC-20 tokens or native ETH stranded on the router.
    /// @dev Access-controlled via the AccessManager authority. The router holds no balance between swaps, so any
    /// standing balance is unintended (mis-sent funds, fee-on-transfer dust, or
    /// a partial-pull remainder). Not `nonReentrant`: it must stay callable and
    /// it moves no in-flight swap funds — swaps are atomic and `nonReentrant`.
    /// @param token The ERC-20 to rescue, or `ETH_SENTINEL` to rescue native ETH.
    /// @param to The recipient of the rescued tokens.
    /// @param amount The amount to transfer.
    function rescueTokens(address token, address to, uint256 amount) external restricted {
        require(to != address(0), ZeroAddress());
        if (token == ETH_SENTINEL) {
            (bool ok,) = payable(to).call{value: amount}("");
            require(ok, ETHTransferFailed());
        } else {
            IERC20(token).safeTransfer(to, amount);
        }
        emit TokensRescued(token, to, amount);
    }

    /// @notice Pauses swaps, blocking new swaps until `unpause` is called.
    /// @dev Access-controlled via the AccessManager authority. Intended for an
    /// instant (zero-delay) guardian role: pausing is fail-safe — it can only
    /// restrict — so it must be able to fire immediately as a circuit breaker.
    /// Quote functions remain callable while paused.
    function pause() external restricted {
        _pause();
    }

    /// @notice Unpauses swaps.
    /// @dev Access-controlled via the AccessManager authority. Kept separate from
    /// the guardian's instant pause: resuming is fail-open, so it is intended for
    /// a deliberate role carrying its own (non-zero) execution delay.
    function unpause() external restricted {
        _unpause();
    }

    /// @dev Gates UUPS upgrades through the `AccessManager`. The `restricted`
    /// modifier keys off the *entering* selector, which for an upgrade is
    /// `upgradeToAndCall(address,bytes)`; assign the upgrade role and its
    /// execution delay to that selector on the manager. Using `restricted` on an
    /// internal function is the documented UUPS+AccessManaged pattern precisely
    /// because the gate resolves against that entrypoint selector.
    function _authorizeUpgrade(address) internal override restricted {}
}
