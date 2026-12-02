// SPDX-License-Identifier: MIT
pragma solidity ^0.8.35;

import {AccessManager} from "@openzeppelin/contracts/access/manager/AccessManager.sol";
import {UUPSUpgradeable} from "@openzeppelin/contracts-upgradeable/proxy/utils/UUPSUpgradeable.sol";
import {PropAMMRouter} from "../../src/PropAMMRouter.sol";

/// @notice The policy of the LIVE mainnet `RouterAccessManager`, for upgrade
/// rehearsals: the same roles, delays and grants as `RouterAccessManager`, but
/// `configureRouter` wires the v1 selector set, i.e. WITHOUT
/// `setMaxSplitVenues`. That is the state the mainnet manager is frozen in:
/// `configureRouter` is one-shot, so the new selector can only be mapped
/// afterwards through `setTargetFunctionRole`, under the router's target admin
/// delay. The new `RouterAccessManager.configureRouter` would hide that step.
contract RouterAccessManagerV1 is AccessManager {
    uint64 public constant UPGRADER_ROLE = 1;
    uint64 public constant GUARDIAN_ROLE = 2;
    uint64 public constant RESUMER_ROLE = 3;
    uint64 public constant LISTING_ROLE = 4;
    uint32 public constant UPGRADE_DELAY = 7 days;
    uint32 public constant RESUME_DELAY = 1 days;
    uint32 public constant LISTING_DELAY = 1 days;
    uint32 public constant ADMIN_DELAY = 7 days;

    bool public routerConfigured;

    constructor(address initialAdmin, address upgrader, address guardian, address resumer, address lister)
        AccessManager(initialAdmin)
    {
        _grantRole(UPGRADER_ROLE, upgrader, 0, UPGRADE_DELAY);
        _grantRole(GUARDIAN_ROLE, guardian, 0, 0);
        _grantRole(RESUMER_ROLE, resumer, 0, RESUME_DELAY);
        _grantRole(LISTING_ROLE, lister, 0, LISTING_DELAY);
    }

    function configureRouter(address router) external onlyAuthorized {
        require(!routerConfigured, "already configured");
        routerConfigured = true;

        _setTargetFunctionRole(router, UUPSUpgradeable.upgradeToAndCall.selector, UPGRADER_ROLE);
        _setTargetFunctionRole(router, PropAMMRouter.setFallbackSwapRouter.selector, UPGRADER_ROLE);
        _setTargetFunctionRole(router, PropAMMRouter.setFallbackQuoter.selector, UPGRADER_ROLE);
        _setTargetFunctionRole(router, PropAMMRouter.setFallbackFee.selector, UPGRADER_ROLE);
        _setTargetFunctionRole(router, PropAMMRouter.setPairFee.selector, UPGRADER_ROLE);
        _setTargetFunctionRole(router, PropAMMRouter.setPairFees.selector, UPGRADER_ROLE);
        _setTargetFunctionRole(router, PropAMMRouter.rescueTokens.selector, UPGRADER_ROLE);
        _setTargetFunctionRole(router, PropAMMRouter.pause.selector, GUARDIAN_ROLE);
        _setTargetFunctionRole(router, PropAMMRouter.unpause.selector, RESUMER_ROLE);
        _setTargetFunctionRole(router, PropAMMRouter.addVenue.selector, LISTING_ROLE);
        _setTargetFunctionRole(router, PropAMMRouter.removeVenue.selector, LISTING_ROLE);

        _setTargetAdminDelay(router, ADMIN_DELAY);
    }
}
