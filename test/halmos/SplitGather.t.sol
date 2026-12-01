// SPDX-License-Identifier: MIT
pragma solidity ^0.8.35;

import {Test} from "forge-std/Test.sol";
import {SymTest} from "halmos-cheatcodes/SymTest.sol";
import {ERC1967Proxy} from "@openzeppelin/contracts/proxy/ERC1967/ERC1967Proxy.sol";
import {AccessManager} from "@openzeppelin/contracts/access/manager/AccessManager.sol";
import {PropAMMRouter} from "../../src/PropAMMRouter.sol";
import {SplitPlanner} from "../../src/libraries/SplitPlanner.sol";
import {SymUniswap} from "./mocks/SymUniswap.sol";
import {SymVenue} from "./mocks/SymVenue.sol";
import {SymFillableVenue} from "./mocks/SymFillableVenue.sol";
import {PlannerHarness} from "./mocks/PlannerHarness.sol";

/// @title No-regret for many venues: turning venue quotes into candidates
/// @notice The last step of the multi-venue no-regret argument. The planner
/// checks (`SplitPlanner.t.sol`) ASSUME their candidates are well formed;
/// this proves `_gatherCandidates` only ever emits such candidates, for venues
/// that quote anything at all (`SymVenue`: blind two-point probe, including
/// the saturation walk-down; `SymFillableVenue`: `IPropAMMFillable`).
///
/// For any venue set and any quotes, every candidate satisfies:
///   G1  its venue is a whitelisted venue from the set, never the Uniswap
///       fallback (`_executeLegs` would run such a leg AS the Uniswap leg),
///       and no venue appears twice;
///   G2  0 < fill <= amountIn and 0 < out <= uint128.max, the bounds the
///       planner checks assume and the no-overflow argument for
///       `proRataMin` relies on;
///   G3  (fill, out) is a quote that venue actually returned: the candidate
///       is the venue's own price, never one the router made up or rescaled.
///
/// Planning with several venues is then covered step by step: candidates
/// (here), sort and waterfall (`SplitPlanner.t.sol`), execution
/// (`SplitExecution.t.sol`), and the arithmetic (`no_regret_lemma.py`).
contract SplitGatherHalmos is Test, SymTest {
    PlannerHarness internal router;
    SymUniswap internal uni;
    SymVenue[] internal venues;

    uint256 internal constant MAX = type(uint128).max;
    address internal constant TIN = address(0x1111);
    address internal constant TOUT = address(0x2222);

    function setUp() public {
        uni = new SymUniswap();
        AccessManager manager = new AccessManager(address(this));
        PlannerHarness impl = new PlannerHarness();
        bytes memory initData = abi.encodeCall(PropAMMRouter.initialize, (address(uni), address(uni), address(manager)));
        router = PlannerHarness(payable(address(new ERC1967Proxy(address(impl), initData))));
    }

    //------------------------------------------------//
    // The whitelist as `_collectVenues` passes it in //
    //------------------------------------------------//

    function check_gather_blind_1(uint256 amountIn) public {
        _addVenues(0, 1);
        _checkGather(_whitelist(), amountIn);
    }

    function check_gather_blind_2(uint256 amountIn) public {
        _addVenues(0, 2);
        _checkGather(_whitelist(), amountIn);
    }

    function check_gather_fillable_1(uint256 amountIn) public {
        _addVenues(1, 0);
        _checkGather(_whitelist(), amountIn);
    }

    function check_gather_fillable_3(uint256 amountIn) public {
        _addVenues(3, 0);
        _checkGather(_whitelist(), amountIn);
    }

    function check_gather_mixed_2(uint256 amountIn) public {
        _addVenues(1, 1);
        _checkGather(_whitelist(), amountIn);
    }

    //------------------------------------------------------------//
    // A hostile venue set: duplicates, the fallback, a stranger //
    //------------------------------------------------------------//

    /// @dev `_collectVenues` reads an `EnumerableSet`, so today the set never
    /// holds a duplicate, and holds the fallback only if an admin whitelisted
    /// it. `_gatherCandidates` defends against both anyway. This checks those
    /// defences directly: each of four slots is ANY of two fillable venues,
    /// the fallback, or a venue that is deployed and quotes like the others but
    /// is NOT whitelisted (one with no code could never quote, so it would not
    /// exercise the whitelist check in `_probeVenue`).
    function check_gather_anyVenueSet(uint256 amountIn) public {
        _addVenues(2, 0);
        address stranger = address(new SymFillableVenue());
        address[] memory set = new address[](4);
        for (uint256 i = 0; i < set.length; i++) {
            // Branches, not `pool[pick]`: Halmos cannot index memory with a
            // symbolic value. Each of the 4^4 sets becomes its own path.
            uint256 pick = svm.createUint256("slot");
            if (pick == 0) set[i] = address(venues[0]);
            else if (pick == 1) set[i] = address(venues[1]);
            else if (pick == 2) set[i] = address(uni);
            else set[i] = stranger;
        }
        _checkGather(set, amountIn);
    }

    //-------//
    // Check //
    //-------//

    function _checkGather(address[] memory set, uint256 a) internal {
        vm.assume(a > 0 && a <= MAX);
        SplitPlanner.Candidate[] memory c = router.gatherCandidates(set, TIN, TOUT, a);

        address fb = router.fallbackSwapRouter();
        for (uint256 i = 0; i < c.length; i++) {
            // G1
            assertTrue(c[i].venue != fb, "G1: the fallback became a candidate");
            assertTrue(router.isWhitelistedVenue(c[i].venue), "G1: candidate venue not whitelisted");
            bool inSet;
            for (uint256 k = 0; k < set.length; k++) {
                inSet = _or(inSet, set[k] == c[i].venue);
            }
            assertTrue(inSet, "G1: candidate venue not in the venue set");
            for (uint256 j = 0; j < i; j++) {
                assertTrue(c[j].venue != c[i].venue, "G1: venue appears twice");
            }
            // G2
            assertGt(c[i].fill, 0, "G2: zero fill");
            assertLe(c[i].fill, a, "G2: fill above amountIn");
            assertGt(c[i].out, 0, "G2: zero out");
            assertLe(c[i].out, MAX, "G2: out above uint128.max");
            // G3
            assertTrue(_quoted(SymVenue(c[i].venue), c[i].fill, c[i].out), "G3: candidate is not a quote of its venue");
        }
    }

    /// @dev Did `venue` ever return `out` for a quote of `fill`? Branch-free,
    /// so the search is one formula rather than a path per recorded quote.
    function _quoted(SymVenue venue, uint256 fill, uint256 out) internal view returns (bool found) {
        for (uint256 k = 0; k < venue.quoteCount(); k++) {
            found = _or(found, _and(venue.quoteSizes(k) == fill, venue.quoteOuts(k) == out));
        }
    }

    //---------//
    // Helpers //
    //---------//

    function _addVenues(uint256 nFillable, uint256 nBlind) internal {
        for (uint256 i = 0; i < nFillable + nBlind; i++) {
            SymVenue v = i < nFillable ? new SymFillableVenue() : new SymVenue();
            venues.push(v);
            router.addVenue(address(v));
        }
    }

    /// @dev The venue set exactly as `_collectVenues` builds it.
    function _whitelist() internal view returns (address[] memory set) {
        uint256 n = router.whitelistedVenueCount();
        set = new address[](n);
        for (uint256 i = 0; i < n; i++) {
            set[i] = router.whitelistedVenueAt(i);
        }
    }

    function _and(bool x, bool y) internal pure returns (bool r) {
        assembly {
            r := and(x, y)
        }
    }

    function _or(bool x, bool y) internal pure returns (bool r) {
        assembly {
            r := or(x, y)
        }
    }
}
