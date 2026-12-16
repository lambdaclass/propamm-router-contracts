// SPDX-License-Identifier: MIT
pragma solidity ^0.8.35;

import {Test} from "forge-std/Test.sol";
import {ERC1967Proxy} from "@openzeppelin/contracts/proxy/ERC1967/ERC1967Proxy.sol";
import {IAccessManager} from "@openzeppelin/contracts/access/manager/IAccessManager.sol";
import {IAccessManaged} from "@openzeppelin/contracts/access/manager/IAccessManaged.sol";
import {UUPSUpgradeable} from "@openzeppelin/contracts-upgradeable/proxy/utils/UUPSUpgradeable.sol";
import {Initializable} from "@openzeppelin/contracts-upgradeable/proxy/utils/Initializable.sol";
import {PropAMMRouter} from "../src/PropAMMRouter.sol";
import {RouterAccessManager} from "../src/RouterAccessManager.sol";
import {MaxSplitVenuesUpdated} from "../src/libraries/Events.sol";
import {MockSwapRouter02} from "./mocks/MockSwapRouter02.sol";
import {MockQuoterV2} from "./mocks/MockQuoterV2.sol";

/// @notice The production policy as `RouterAccessManager` codifies it, on a
/// fresh deploy: a separate upgrader on the 7-day delay, no admin key left.
/// Time is read with `vm.getBlockTimestamp()`: under `via_ir` a `block.timestamp`
/// read can be reused across a `vm.warp`.
contract RouterAccessManagerTest is Test {
    RouterAccessManager internal manager;
    PropAMMRouter internal router;
    address internal proxy;

    address internal bootstrap = makeAddr("bootstrap");
    address internal upgrader = makeAddr("upgrader");
    address internal guardian = makeAddr("guardian");
    address internal resumer = makeAddr("resumer");
    address internal lister = makeAddr("lister");
    address internal attacker = makeAddr("attacker");

    function setUp() public {
        manager = new RouterAccessManager(bootstrap, upgrader, guardian, resumer, lister);
        PropAMMRouter impl = new PropAMMRouter();
        MockSwapRouter02 uni = new MockSwapRouter02();
        MockQuoterV2 quoter = new MockQuoterV2();
        proxy = address(
            new ERC1967Proxy(
                address(impl),
                abi.encodeCall(PropAMMRouter.initialize, (address(uni), address(quoter), address(manager)))
            )
        );
        router = PropAMMRouter(payable(proxy));

        vm.startPrank(bootstrap);
        manager.configureRouter(proxy);
        manager.renounceRole(manager.ADMIN_ROLE(), bootstrap);
        vm.stopPrank();
    }

    function test_configureRouter_wiresEverySelector() public view {
        uint64 upg = manager.UPGRADER_ROLE();
        assertEq(manager.getTargetFunctionRole(proxy, UUPSUpgradeable.upgradeToAndCall.selector), upg);
        assertEq(manager.getTargetFunctionRole(proxy, PropAMMRouter.setFallbackSwapRouter.selector), upg);
        assertEq(manager.getTargetFunctionRole(proxy, PropAMMRouter.setFallbackQuoter.selector), upg);
        assertEq(manager.getTargetFunctionRole(proxy, PropAMMRouter.setFallbackFee.selector), upg);
        assertEq(manager.getTargetFunctionRole(proxy, PropAMMRouter.setPairFee.selector), upg);
        assertEq(manager.getTargetFunctionRole(proxy, PropAMMRouter.setPairFees.selector), upg);
        assertEq(manager.getTargetFunctionRole(proxy, PropAMMRouter.setMaxSplitVenues.selector), upg);
        assertEq(manager.getTargetFunctionRole(proxy, PropAMMRouter.rescueTokens.selector), upg);
        assertEq(manager.getTargetFunctionRole(proxy, PropAMMRouter.pause.selector), manager.GUARDIAN_ROLE());
        assertEq(manager.getTargetFunctionRole(proxy, PropAMMRouter.unpause.selector), manager.RESUMER_ROLE());
        assertEq(manager.getTargetFunctionRole(proxy, PropAMMRouter.addVenue.selector), manager.LISTING_ROLE());
        assertEq(manager.getTargetFunctionRole(proxy, PropAMMRouter.removeVenue.selector), manager.LISTING_ROLE());
        // Not `restricted`, so deliberately left unmapped (=> ADMIN_ROLE).
        assertEq(manager.getTargetFunctionRole(proxy, PropAMMRouter.initializeV3.selector), manager.ADMIN_ROLE());
    }

    function test_setMaxSplitVenues_upgraderAfterSevenDays() public {
        bytes memory data = abi.encodeCall(PropAMMRouter.setMaxSplitVenues, (30));
        vm.prank(upgrader);
        (bytes32 id,) = manager.schedule(proxy, data, 0);

        vm.warp(vm.getBlockTimestamp() + manager.UPGRADE_DELAY() - 1);
        vm.prank(upgrader);
        vm.expectRevert(abi.encodeWithSelector(IAccessManager.AccessManagerNotReady.selector, id));
        manager.execute(proxy, data);

        vm.warp(vm.getBlockTimestamp() + 1);
        vm.expectEmit(true, true, true, true, proxy);
        emit MaxSplitVenuesUpdated(20, 30);
        vm.prank(upgrader);
        manager.execute(proxy, data);
        assertEq(router.maxSplitVenues(), 30);
    }

    /// @dev The upgrader holds the role, but only behind its delay: a direct
    /// call with nothing scheduled finds no operation to consume.
    function test_setMaxSplitVenues_upgraderCannotSkipTheDelay() public {
        bytes memory data = abi.encodeCall(PropAMMRouter.setMaxSplitVenues, (30));
        bytes32 id = manager.hashOperation(upgrader, proxy, data);
        vm.prank(upgrader);
        vm.expectRevert(abi.encodeWithSelector(IAccessManager.AccessManagerNotScheduled.selector, id));
        router.setMaxSplitVenues(30);
        assertEq(router.maxSplitVenues(), 20);
    }

    function test_setMaxSplitVenues_otherRolesCannotCall() public {
        address[4] memory others = [guardian, resumer, lister, attacker];
        for (uint256 i = 0; i < others.length; i++) {
            vm.prank(others[i]);
            vm.expectRevert(abi.encodeWithSelector(IAccessManaged.AccessManagedUnauthorized.selector, others[i]));
            router.setMaxSplitVenues(0);

            vm.prank(others[i]);
            vm.expectRevert(
                abi.encodeWithSelector(
                    IAccessManager.AccessManagerUnauthorizedCall.selector,
                    others[i],
                    proxy,
                    PropAMMRouter.setMaxSplitVenues.selector
                )
            );
            manager.schedule(proxy, abi.encodeCall(PropAMMRouter.setMaxSplitVenues, (0)), 0);
        }
        assertEq(router.maxSplitVenues(), 20);
    }

    /// @dev On a fresh deploy the router is already at version 3, so
    /// `initializeV3` is dead for everyone — it cannot undo a cap the upgrader
    /// set — and a later upgrade cannot carry it as a payload either.
    function test_initializeV3_deadOnFreshDeploy() public {
        bytes memory setCap = abi.encodeCall(PropAMMRouter.setMaxSplitVenues, (3));
        vm.prank(upgrader);
        manager.schedule(proxy, setCap, 0);
        vm.warp(vm.getBlockTimestamp() + 7 days);
        vm.prank(upgrader);
        manager.execute(proxy, setCap);

        address[3] memory callers = [attacker, upgrader, address(manager)];
        for (uint256 i = 0; i < callers.length; i++) {
            vm.prank(callers[i]);
            vm.expectRevert(Initializable.InvalidInitialization.selector);
            router.initializeV3();
        }
        assertEq(router.maxSplitVenues(), 3);

        address nextImpl = address(new PropAMMRouter());
        bytes memory upgrade = abi.encodeCall(
            UUPSUpgradeable.upgradeToAndCall, (nextImpl, abi.encodeCall(PropAMMRouter.initializeV3, ()))
        );
        vm.prank(upgrader);
        manager.schedule(proxy, upgrade, 0);
        vm.warp(vm.getBlockTimestamp() + 7 days);
        vm.prank(upgrader);
        vm.expectRevert(Initializable.InvalidInitialization.selector);
        manager.execute(proxy, upgrade);

        // A plain upgrade (empty payload) is the version-3 -> version-3 path.
        bytes memory plain = abi.encodeCall(UUPSUpgradeable.upgradeToAndCall, (nextImpl, ""));
        vm.prank(upgrader);
        manager.schedule(proxy, plain, 0);
        vm.warp(vm.getBlockTimestamp() + 7 days);
        vm.prank(upgrader);
        manager.execute(proxy, plain);
        assertEq(router.maxSplitVenues(), 3);
    }
}
