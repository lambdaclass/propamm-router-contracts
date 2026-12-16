// SPDX-License-Identifier: MIT
pragma solidity ^0.8.35;

import {Test} from "forge-std/Test.sol";
import {ERC1967Proxy} from "@openzeppelin/contracts/proxy/ERC1967/ERC1967Proxy.sol";
import {IAccessManager} from "@openzeppelin/contracts/access/manager/IAccessManager.sol";
import {IAccessManaged} from "@openzeppelin/contracts/access/manager/IAccessManaged.sol";
import {UUPSUpgradeable} from "@openzeppelin/contracts-upgradeable/proxy/utils/UUPSUpgradeable.sol";
import {Initializable} from "@openzeppelin/contracts-upgradeable/proxy/utils/Initializable.sol";
import {PropAMMRouter} from "../src/PropAMMRouter.sol";
import {USDC, USDT, WETH} from "../src/libraries/Constants.sol";
import "../src/libraries/Errors.sol";
import {MaxSplitVenuesUpdated} from "../src/libraries/Events.sol";
import {MockERC20} from "./mocks/MockERC20.sol";
import {MockSwapRouter02} from "./mocks/MockSwapRouter02.sol";
import {MockQuoterV2} from "./mocks/MockQuoterV2.sol";
import {PropAMMRouterV1Stub, RestrictedInitializeV3Stub, ReinitializerTwoStub} from "./mocks/PropAMMRouterV1Stub.sol";
import {RouterAccessManagerV1} from "./mocks/RouterAccessManagerV1.sol";

/// @notice Rehearses the mainnet upgrade: a proxy running the v1
/// implementation at `Initializable` version 2, like the live one (initialized
/// at version 1, then moved to 2 by an earlier upgrade), with no
/// `maxSplitVenues` and 12 venues listed, governed by an access manager whose one-shot
/// `configureRouter` already ran with the v1 selector set — so `UPGRADER_ROLE`
/// has `upgradeToAndCall` but not `setMaxSplitVenues`. Roles mirror production:
/// the upgrader is a separate account holding `UPGRADER_ROLE` with the 7-day
/// delay, and `ADMIN_ROLE` sits with governance on a 7-day execution delay after
/// the bootstrap admin renounced it. Unlike the other suites, nobody here has a
/// delay-0 admin key that would pass any gate.
///
/// Time is read with `vm.getBlockTimestamp()`, never `block.timestamp`: under
/// `via_ir` the optimizer may reuse one `block.timestamp` read across a
/// `vm.warp`, which would warp BACKWARDS on the second step of a multi-step flow.
contract PropAMMRouterUpgradeV2Test is Test {
    bytes32 internal constant INITIALIZABLE_SLOT = 0xf0c57e16840df040f15088dc2f81fe391c3923bec73e23a9662efc9c229c6a00;
    bytes32 internal constant IMPLEMENTATION_SLOT = 0x360894a13ba1a3210667c828492db98dca3e2076cc3735a920a3ca505d382bbc;
    /// @dev `maxSplitVenues`' slot: after the v1 variables (slots 0-4).
    bytes32 internal constant MAX_SPLIT_VENUES_SLOT = bytes32(uint256(5));
    uint256 internal constant LIVE_VENUES = 12;

    RouterAccessManagerV1 internal manager;
    PropAMMRouter internal router;
    address internal proxy;
    address internal newImpl;
    MockSwapRouter02 internal uni;
    MockQuoterV2 internal quoter;
    MockERC20 internal tin;
    MockERC20 internal tout;

    address internal bootstrap = makeAddr("bootstrap");
    address internal gov = makeAddr("gov");
    address internal upgrader = makeAddr("upgraderSafe");
    address internal guardian = makeAddr("guardian");
    address internal resumer = makeAddr("resumer");
    address internal lister = makeAddr("lister");
    address internal attacker = makeAddr("attacker");
    address internal user = makeAddr("user");
    address internal recipient = makeAddr("recipient");

    function setUp() public {
        uni = new MockSwapRouter02();
        quoter = new MockQuoterV2();
        tin = new MockERC20("TokenIn", "TIN");
        tout = new MockERC20("TokenOut", "TOUT");

        manager = new RouterAccessManagerV1(bootstrap, upgrader, guardian, resumer, lister);
        PropAMMRouterV1Stub v1Impl = new PropAMMRouterV1Stub();
        proxy = address(
            new ERC1967Proxy(
                address(v1Impl),
                abi.encodeCall(PropAMMRouterV1Stub.initialize, (address(uni), address(quoter), address(manager)))
            )
        );

        vm.startPrank(bootstrap);
        manager.configureRouter(proxy);
        manager.grantRole(manager.ADMIN_ROLE(), gov, 7 days);
        manager.renounceRole(manager.ADMIN_ROLE(), bootstrap);
        vm.stopPrank();

        // The live proxy is at version 2, not 1 (see the stub).
        PropAMMRouterV1Stub(proxy).reinitializeV2();

        _listVenues(0, LIVE_VENUES);

        router = PropAMMRouter(payable(proxy));
        newImpl = address(new PropAMMRouter());
    }

    //---------//
    // Helpers //
    //---------//

    function _initializeV3Payload() internal pure returns (bytes memory) {
        return abi.encodeCall(PropAMMRouter.initializeV3, ());
    }

    function _upgradeCall(address impl, bytes memory payload) internal pure returns (bytes memory) {
        return abi.encodeCall(UUPSUpgradeable.upgradeToAndCall, (impl, payload));
    }

    /// @dev `caller` schedules `data` on `target` through the manager and the
    /// clock is moved past the longest delay in play (7 days).
    function _scheduleAndWait(address caller, address target, bytes memory data) internal {
        vm.prank(caller);
        manager.schedule(target, data, 0);
        vm.warp(vm.getBlockTimestamp() + 7 days);
    }

    /// @dev The production upgrade: schedule, wait, then `execute` from the
    /// same account, so the router sees the MANAGER as `msg.sender`.
    function _upgradeViaManager(address impl, bytes memory payload) internal {
        bytes memory data = _upgradeCall(impl, payload);
        _scheduleAndWait(upgrader, proxy, data);
        vm.prank(upgrader);
        manager.execute(proxy, data);
    }

    /// @dev Lists venues `[from, to)` through `LISTING_ROLE`'s 1-day delay.
    function _listVenues(uint256 from, uint256 to) internal {
        for (uint256 i = from; i < to; i++) {
            vm.prank(lister);
            manager.schedule(proxy, abi.encodeCall(PropAMMRouter.addVenue, (_venue(i))), 0);
        }
        vm.warp(vm.getBlockTimestamp() + 1 days);
        for (uint256 i = from; i < to; i++) {
            vm.prank(lister);
            manager.execute(proxy, abi.encodeCall(PropAMMRouter.addVenue, (_venue(i))));
        }
    }

    /// @dev Codeless venues: their probes fail, so a split admitted past the
    /// cap check routes the whole order through Uniswap.
    function _venue(uint256 i) internal pure returns (address) {
        return address(uint160(0xD0000 + i));
    }

    function _version() internal view returns (uint64) {
        return uint64(uint256(vm.load(proxy, INITIALIZABLE_SLOT)));
    }

    function _split() internal returns (uint256) {
        tin.mint(user, 1000e18);
        vm.startPrank(user);
        tin.approve(proxy, 1000e18);
        uint256 out = router.swapSplitV1(address(tin), address(tout), 1000e18, 0, recipient, vm.getBlockTimestamp() + 1);
        vm.stopPrank();
        return out;
    }

    function _expectSplitReverts(bytes memory reason) internal {
        tin.mint(user, 1000e18);
        vm.startPrank(user);
        tin.approve(proxy, 1000e18);
        vm.expectRevert(reason);
        router.swapSplitV1(address(tin), address(tout), 1000e18, 0, recipient, vm.getBlockTimestamp() + 1);
        vm.stopPrank();
    }

    //-------------------------//
    // The v1 starting point   //
    //-------------------------//

    function test_rehearsal_startsFromTheLiveProxyState() public view {
        assertEq(_version(), 2);
        assertEq(vm.load(proxy, MAX_SPLIT_VENUES_SLOT), bytes32(0));
        assertEq(PropAMMRouterV1Stub(proxy).whitelistedVenueCount(), LIVE_VENUES);
        assertEq(manager.getTargetFunctionRole(proxy, UUPSUpgradeable.upgradeToAndCall.selector), 1);
        // The selectors the v2 upgrade introduces are unmapped (=> ADMIN_ROLE).
        assertEq(manager.getTargetFunctionRole(proxy, PropAMMRouter.setMaxSplitVenues.selector), 0);
        assertEq(manager.getTargetFunctionRole(proxy, PropAMMRouter.initializeV3.selector), 0);
        (bool isAdmin,) = manager.hasRole(manager.ADMIN_ROLE(), upgrader);
        assertFalse(isAdmin);
    }

    //---------------------------------//
    // The upgrade, on both paths      //
    //---------------------------------//

    /// @dev The runbook path: Safe schedules on the manager, then executes.
    function test_rehearsal_upgradeViaManagerExecute() public {
        bytes memory data = _upgradeCall(newImpl, _initializeV3Payload());
        _scheduleAndWait(upgrader, proxy, data);

        vm.expectEmit(true, true, true, true, proxy);
        emit MaxSplitVenuesUpdated(0, 20);
        vm.expectEmit(true, true, true, true, proxy);
        emit Initializable.Initialized(3);
        vm.prank(upgrader);
        manager.execute(proxy, data);

        _assertMigrated();
    }

    /// @dev README's alternative: after scheduling, the upgrader calls the
    /// proxy directly and `restricted` consumes the schedule. Here the nested
    /// `initializeV3` sees the UPGRADER, not the manager, as `msg.sender`.
    function test_rehearsal_upgradeDirectAfterSchedule() public {
        bytes memory payload = _initializeV3Payload();
        _scheduleAndWait(upgrader, proxy, _upgradeCall(newImpl, payload));

        vm.prank(upgrader);
        router.upgradeToAndCall(newImpl, payload);

        _assertMigrated();
    }

    function test_rehearsal_upgradeNeedsTheDelay() public {
        bytes memory data = _upgradeCall(newImpl, _initializeV3Payload());
        vm.prank(upgrader);
        (bytes32 id,) = manager.schedule(proxy, data, 0);
        vm.warp(vm.getBlockTimestamp() + 7 days - 1);
        vm.prank(upgrader);
        vm.expectRevert(abi.encodeWithSelector(IAccessManager.AccessManagerNotReady.selector, id));
        manager.execute(proxy, data);
    }

    function test_rehearsal_onlyUpgraderCanUpgrade() public {
        bytes memory data = _upgradeCall(newImpl, _initializeV3Payload());
        address[3] memory others = [attacker, lister, gov];
        for (uint256 i = 0; i < others.length; i++) {
            vm.prank(others[i]);
            vm.expectRevert(
                abi.encodeWithSelector(
                    IAccessManager.AccessManagerUnauthorizedCall.selector,
                    others[i],
                    proxy,
                    UUPSUpgradeable.upgradeToAndCall.selector
                )
            );
            manager.schedule(proxy, data, 0);
        }
    }

    function _assertMigrated() internal {
        // Code and initializer version moved; the cap is in place.
        assertEq(address(uint160(uint256(vm.load(proxy, IMPLEMENTATION_SLOT)))), newImpl);
        assertEq(_version(), 3);
        assertEq(router.maxSplitVenues(), 20);

        // Every v1 value survived the layout change.
        assertEq(router.authority(), address(manager));
        assertEq(router.fallbackSwapRouter(), address(uni));
        assertEq(router.fallbackQuoter(), address(quoter));
        assertEq(router.fallbackFee(), 3000);
        assertEq(router.getPairFee(USDC, USDT), 100);
        assertEq(router.getPairFee(WETH, USDT), 500);
        assertEq(router.getPairFee(WETH, USDC), 500);
        assertFalse(router.paused());
        assertEq(router.whitelistedVenueCount(), LIVE_VENUES);
        for (uint256 i = 0; i < LIVE_VENUES; i++) {
            assertTrue(router.isWhitelistedVenue(_venue(i)));
        }

        // The split works at the live 12, and keeps working up to 20.
        uni.setAmountOut(990e18);
        assertTrue(router.isSplitAvailable());
        assertEq(_split(), 990e18);

        _listVenues(LIVE_VENUES, 20);
        assertTrue(router.isSplitAvailable());
        assertEq(_split(), 990e18);

        _listVenues(20, 21);
        assertFalse(router.isSplitAvailable());
        _expectSplitReverts(abi.encodeWithSelector(TooManyVenues.selector, 21));
    }

    //------------------------------------//
    // No re-run, no hijack               //
    //------------------------------------//

    function test_rehearsal_initializeV3CannotBeRerun() public {
        _upgradeViaManager(newImpl, _initializeV3Payload());

        address[4] memory callers = [attacker, upgrader, gov, address(manager)];
        for (uint256 i = 0; i < callers.length; i++) {
            vm.prank(callers[i]);
            vm.expectRevert(Initializable.InvalidInitialization.selector);
            router.initializeV3();
        }

        // Nor can a second upgrade replay it as its payload.
        address otherImpl = address(new PropAMMRouter());
        bytes memory data = _upgradeCall(otherImpl, _initializeV3Payload());
        _scheduleAndWait(upgrader, proxy, data);
        vm.prank(upgrader);
        vm.expectRevert(Initializable.InvalidInitialization.selector);
        manager.execute(proxy, data);

        assertEq(_version(), 3);
        assertEq(router.maxSplitVenues(), 20);
    }

    function test_rehearsal_initializeCannotBeRerunAfterUpgrade() public {
        _upgradeViaManager(newImpl, _initializeV3Payload());

        vm.prank(attacker);
        vm.expectRevert(Initializable.InvalidInitialization.selector);
        router.initialize(attacker, attacker, attacker);
        assertEq(router.authority(), address(manager));
    }

    /// @dev Operator error: the upgrade goes through with EMPTY data, leaving
    /// the proxy at version 2 on the new code. `initialize` must stay closed
    /// (it is `reinitializer(3)`, which alone would admit version 2), and the
    /// only thing an outsider can do is what the payload should have done.
    function test_rehearsal_upgradeWithoutPayload_leavesNothingToHijack() public {
        _upgradeViaManager(newImpl, "");

        assertEq(_version(), 2);
        assertEq(router.maxSplitVenues(), 0);
        assertFalse(router.isSplitAvailable());
        _expectSplitReverts(abi.encodeWithSelector(TooManyVenues.selector, LIVE_VENUES));

        // The real prize: re-running `initialize` with a hostile authority.
        vm.prank(attacker);
        vm.expectRevert(Initializable.InvalidInitialization.selector);
        router.initialize(attacker, attacker, attacker);
        assertEq(router.authority(), address(manager));
        assertEq(router.fallbackSwapRouter(), address(uni));

        // `initializeV3` takes no input: anyone may finish the migration, but
        // only to the default, and only once.
        vm.prank(attacker);
        router.initializeV3();
        assertEq(router.maxSplitVenues(), 20);
        assertEq(_version(), 3);
        vm.prank(attacker);
        vm.expectRevert(Initializable.InvalidInitialization.selector);
        router.initializeV3();
    }

    /// @dev Negative control for leaving `initializeV3` un-`restricted`: with a
    /// `restricted` migration, the upgrade reverts on BOTH paths, because the
    /// nested check runs against the initializer's own selector.
    function test_rehearsal_restrictedInitializerWouldBrickTheUpgrade() public {
        address restrictedImpl = address(new RestrictedInitializeV3Stub());
        bytes memory payload = abi.encodeCall(RestrictedInitializeV3Stub.initializeV3, ());
        bytes memory data = _upgradeCall(restrictedImpl, payload);

        // Via execute: the manager's execution context covers only
        // `upgradeToAndCall`, not the initializer.
        _scheduleAndWait(upgrader, proxy, data);
        vm.prank(upgrader);
        vm.expectRevert(abi.encodeWithSelector(IAccessManaged.AccessManagedUnauthorized.selector, address(manager)));
        manager.execute(proxy, data);

        // Direct: the initializer's selector is unmapped, i.e. ADMIN_ROLE.
        vm.prank(upgrader);
        vm.expectRevert(abi.encodeWithSelector(IAccessManaged.AccessManagedUnauthorized.selector, upgrader));
        router.upgradeToAndCall(restrictedImpl, payload);

        assertEq(_version(), 2);
    }

    /// @dev Regression: the live proxy is already at version 2, so a migration
    /// under `reinitializer(2)` (the first draft's `initializeV2`) reverts, and
    /// takes the whole upgrade down with it, after the full 7-day wait.
    function test_rehearsal_reinitializerTwoPayloadRevertsOnTheLiveProxy() public {
        address v2Impl = address(new ReinitializerTwoStub());
        bytes memory data = _upgradeCall(v2Impl, abi.encodeCall(ReinitializerTwoStub.initializeV2, ()));
        _scheduleAndWait(upgrader, proxy, data);
        vm.prank(upgrader);
        vm.expectRevert(Initializable.InvalidInitialization.selector);
        manager.execute(proxy, data);
        assertEq(_version(), 2);
    }

    /// @dev `reinitializer(3)` also admits a proxy still at version 1, so the
    /// same payload migrates a proxy that never had the version-2 upgrade.
    function test_rehearsal_migratesAVersionOneProxyToo() public {
        PropAMMRouterV1Stub v1Impl = new PropAMMRouterV1Stub();
        address fresh = address(
            new ERC1967Proxy(
                address(v1Impl),
                abi.encodeCall(PropAMMRouterV1Stub.initialize, (address(uni), address(quoter), address(manager)))
            )
        );
        assertEq(uint64(uint256(vm.load(fresh, INITIALIZABLE_SLOT))), 1);

        // This manager's `configureRouter` already ran for `proxy`, so `fresh`
        // is unmapped: `upgradeToAndCall` falls back to ADMIN_ROLE (gov).
        bytes memory data = _upgradeCall(newImpl, _initializeV3Payload());
        _scheduleAndWait(gov, fresh, data);
        vm.prank(gov);
        manager.execute(fresh, data);

        assertEq(uint64(uint256(vm.load(fresh, INITIALIZABLE_SLOT))), 3);
        assertEq(PropAMMRouter(payable(fresh)).maxSplitVenues(), 20);
    }

    //-----------------------------------------------//
    // Wiring setMaxSplitVenues on the live manager  //
    //-----------------------------------------------//

    /// @dev On the live manager `setMaxSplitVenues` is unmapped, so it falls
    /// to `ADMIN_ROLE` and the upgrader cannot even schedule it. Governance maps
    /// it to `UPGRADER_ROLE` with `setTargetFunctionRole`, which waits out the
    /// longer of its own execution delay and the router's target admin delay
    /// (both 7 days). Only then does the upgrader's usual 7-day flow work.
    function test_rehearsal_mapSetMaxSplitVenuesOnLiveManager() public {
        _upgradeViaManager(newImpl, _initializeV3Payload());

        bytes memory setCap = abi.encodeCall(PropAMMRouter.setMaxSplitVenues, (25));
        vm.prank(upgrader);
        vm.expectRevert(
            abi.encodeWithSelector(
                IAccessManager.AccessManagerUnauthorizedCall.selector,
                upgrader,
                proxy,
                PropAMMRouter.setMaxSplitVenues.selector
            )
        );
        manager.schedule(proxy, setCap, 0);

        bytes4[] memory selectors = new bytes4[](1);
        selectors[0] = PropAMMRouter.setMaxSplitVenues.selector;
        bytes memory wire = abi.encodeCall(IAccessManager.setTargetFunctionRole, (proxy, selectors, 1));

        // Not instant, even for governance.
        vm.prank(gov);
        (bytes32 wireId,) = manager.schedule(address(manager), wire, 0);
        vm.warp(vm.getBlockTimestamp() + 7 days - 1);
        vm.prank(gov);
        vm.expectRevert(abi.encodeWithSelector(IAccessManager.AccessManagerNotReady.selector, wireId));
        manager.execute(address(manager), wire);
        vm.warp(vm.getBlockTimestamp() + 1);
        vm.prank(gov);
        manager.execute(address(manager), wire);
        assertEq(manager.getTargetFunctionRole(proxy, PropAMMRouter.setMaxSplitVenues.selector), 1);

        _scheduleAndWait(upgrader, proxy, setCap);
        vm.expectEmit(true, true, true, true, proxy);
        emit MaxSplitVenuesUpdated(20, 25);
        vm.prank(upgrader);
        manager.execute(proxy, setCap);
        assertEq(router.maxSplitVenues(), 25);

        // Still not callable by anyone else.
        vm.prank(attacker);
        vm.expectRevert(abi.encodeWithSelector(IAccessManaged.AccessManagedUnauthorized.selector, attacker));
        router.setMaxSplitVenues(0);
    }
}
