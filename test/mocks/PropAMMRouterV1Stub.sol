// SPDX-License-Identifier: MIT
pragma solidity ^0.8.35;

import {EnumerableSet} from "@openzeppelin/contracts/utils/structs/EnumerableSet.sol";
import {ReentrancyGuardTransient} from "@openzeppelin/contracts/utils/ReentrancyGuardTransient.sol";
import {UUPSUpgradeable} from "@openzeppelin/contracts-upgradeable/proxy/utils/UUPSUpgradeable.sol";
import {Initializable} from "@openzeppelin/contracts-upgradeable/proxy/utils/Initializable.sol";
import {
    AccessManagedUpgradeable
} from "@openzeppelin/contracts-upgradeable/access/manager/AccessManagedUpgradeable.sol";
import {PausableUpgradeable} from "@openzeppelin/contracts-upgradeable/utils/PausableUpgradeable.sol";
import {USDC, USDT, WETH} from "../../src/libraries/Constants.sol";

/// @notice Storage- and upgrade-path stand-in for the LIVE v1 router (the
/// mainnet implementation, built from `771e928`) in upgrade rehearsals.
/// @dev The current source can no longer produce a v1 proxy: its `initialize`
/// lands on version 3 and seeds `maxSplitVenues`. This stub reproduces exactly
/// the parts of v1 an upgrade touches, and nothing else:
///  - the same base contracts in the same order (so the same ERC-7201
///    namespaces) and the same five state variables in the same order, so it
///    has the v1 storage layout;
///  - `initialize` under the plain `initializer` modifier, leaving the proxy at
///    `Initializable` version 1, with v1's fallback fee and seeded pair tiers;
///  - `reinitializeV2`, a no-op `reinitializer(2)` standing in for the earlier
///    upgrade that took the live proxy to version 2 (`Initialized(2)` at block
///    25275594). Call it after `initialize` to get the live proxy's state;
///  - `addVenue` and `_authorizeUpgrade` behind `restricted`, so the upgrade is
///    authorized by v1 code, as it will be on mainnet (in UUPS the OLD
///    implementation runs `upgradeToAndCall`).
/// Keep the state variables in lockstep with `PropAMMRouter`'s v1 prefix.
contract PropAMMRouterV1Stub is
    ReentrancyGuardTransient,
    Initializable,
    PausableUpgradeable,
    AccessManagedUpgradeable,
    UUPSUpgradeable
{
    using EnumerableSet for EnumerableSet.AddressSet;

    address public fallbackSwapRouter;
    address public fallbackQuoter;
    uint24 public fallbackFee;
    mapping(bytes32 pairKey => uint24 fee) private _pairFee;
    EnumerableSet.AddressSet private _whitelistedVenues;

    /// @custom:oz-upgrades-unsafe-allow constructor
    constructor() {
        _disableInitializers();
    }

    function initialize(address fallbackSwapRouter_, address fallbackQuoter_, address authority_) public initializer {
        fallbackSwapRouter = fallbackSwapRouter_;
        fallbackQuoter = fallbackQuoter_;
        fallbackFee = 3000;
        _pairFee[_pairKey(USDT, USDC)] = 100;
        _pairFee[_pairKey(USDT, WETH)] = 500;
        _pairFee[_pairKey(USDC, WETH)] = 500;
        __AccessManaged_init(authority_);
        __Pausable_init();
    }

    /// @dev Stand-in for the earlier mainnet upgrade that moved the live proxy
    /// to `Initializable` version 2. Not `restricted`: only the version matters.
    function reinitializeV2() external reinitializer(2) {}

    function addVenue(address venue) external restricted {
        require(_whitelistedVenues.add(venue), "already listed");
    }

    function whitelistedVenueCount() external view returns (uint256) {
        return _whitelistedVenues.length();
    }

    function _pairKey(address tokenA, address tokenB) private pure returns (bytes32) {
        (address a, address b) = tokenA < tokenB ? (tokenA, tokenB) : (tokenB, tokenA);
        return keccak256(abi.encodePacked(a, b));
    }

    function _authorizeUpgrade(address) internal override restricted {}
}

/// @notice Negative control for `PropAMMRouter.initializeV3`'s missing
/// `restricted`: an implementation whose migration IS `restricted`. The
/// rehearsal shows an upgrade carrying this payload reverts on both upgrade
/// paths, which is why the real `initializeV3` cannot be gated that way.
contract RestrictedInitializeV3Stub is PropAMMRouterV1Stub {
    function initializeV3() external restricted reinitializer(3) {}
}

/// @notice Regression control for the version the migration targets: an
/// implementation whose migration is `reinitializer(2)`, as `PropAMMRouter`'s
/// first draft (`initializeV2`) was. On the live proxy, already at version 2,
/// an upgrade carrying it reverts `InvalidInitialization`.
contract ReinitializerTwoStub is PropAMMRouterV1Stub {
    function initializeV2() external reinitializer(2) {}
}
