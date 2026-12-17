// SPDX-License-Identifier: MIT
pragma solidity ^0.8.35;

import {Test, Vm} from "forge-std/Test.sol";
import {ERC1967Proxy} from "@openzeppelin/contracts/proxy/ERC1967/ERC1967Proxy.sol";
import {AccessManager} from "@openzeppelin/contracts/access/manager/AccessManager.sol";
import {IPropAMMRouter} from "../src/interfaces/IPropAMMRouter.sol";
import {PropAMMRouter} from "../src/PropAMMRouter.sol";
import {MockERC20} from "./mocks/MockERC20.sol";
import {MockWETH} from "./mocks/MockWETH.sol";
import {MockCappedPropAMM} from "./mocks/MockCappedPropAMM.sol";
import {MockFillablePropAMM} from "./mocks/MockFillablePropAMM.sol";
import {MockConcaveUniswap} from "./mocks/MockConcaveUniswap.sol";
import {MockThievingQuoteVenue} from "./mocks/MockThievingQuoteVenue.sol";
import {IPropAMMFillable} from "../src/interfaces/IPropAMMFillable.sol";
import {ETH_SENTINEL, WETH} from "../src/libraries/Constants.sol";
import "../src/libraries/Errors.sol";

/// @dev Every router here prices and swaps the fallback through one
/// `MockConcaveUniswap`, whose quote and swap share one curve and keep no
/// state, so a quote and a swap taken in the same state must agree exactly.
contract PropAMMRouterQuoteSplitTest is Test {
    PropAMMRouter internal router;
    MockConcaveUniswap internal uni;
    MockERC20 internal tin;
    MockERC20 internal tout;

    address internal user = address(0xBEEF);
    address internal recipient = address(0xCAFE);
    address internal quoter = address(0xA11CE);

    struct Executed {
        address venue;
        uint256 amountIn;
        uint256 amountOut;
    }

    function setUp() public {
        uni = new MockConcaveUniswap();
        tin = new MockERC20("TokenIn", "TIN");
        tout = new MockERC20("TokenOut", "TOUT");

        AccessManager manager = new AccessManager(address(this));
        PropAMMRouter impl = new PropAMMRouter();
        bytes memory initData = abi.encodeCall(PropAMMRouter.initialize, (address(uni), address(uni), address(manager)));
        router = PropAMMRouter(payable(address(new ERC1967Proxy(address(impl), initData))));
    }

    function _uniOut(uint256 amountIn) internal view returns (uint256) {
        return uni.reserveOut() * amountIn / (uni.reserveIn() + amountIn);
    }

    function _fillable(uint256 fill, uint256 out) internal returns (address) {
        MockFillablePropAMM v = new MockFillablePropAMM();
        v.setFillable(fill);
        v.setOut(out);
        v.setAmountOut(out);
        router.addVenue(address(v));
        return address(v);
    }

    function _capped(uint256 cap, uint256 rateBps) internal returns (address) {
        MockCappedPropAMM v = new MockCappedPropAMM();
        v.setCap(cap);
        v.setRateBps(rateBps);
        router.addVenue(address(v));
        return address(v);
    }

    function _quote(uint256 amountIn) internal returns (uint256 amountOut, IPropAMMRouter.QuotedLeg[] memory legs) {
        vm.prank(quoter);
        (amountOut, legs) = router.quoteSplitV1(address(tin), address(tout), amountIn);
    }

    /// @dev Runs `swapSplitV1` for `amountIn` with `amountOutMin` and returns
    /// what it delivered and its `Swapped` events, in emission order.
    function _swap(uint256 amountIn, uint256 amountOutMin)
        internal
        returns (uint256 delivered, Executed[] memory executed)
    {
        tin.mint(user, amountIn);
        vm.prank(user);
        tin.approve(address(router), amountIn);

        vm.recordLogs();
        vm.prank(user);
        delivered = router.swapSplitV1(address(tin), address(tout), amountIn, amountOutMin, recipient, block.timestamp);
        executed = _swappedEvents(vm.getRecordedLogs());
    }

    function _swappedEvents(Vm.Log[] memory logs) internal pure returns (Executed[] memory executed) {
        uint256 n;
        for (uint256 i = 0; i < logs.length; i++) {
            if (logs[i].topics.length > 0 && logs[i].topics[0] == IPropAMMRouter.Swapped.selector) n++;
        }
        executed = new Executed[](n);
        n = 0;
        for (uint256 i = 0; i < logs.length; i++) {
            if (logs[i].topics.length > 0 && logs[i].topics[0] == IPropAMMRouter.Swapped.selector) {
                (uint256 amountIn, uint256 amountOut,, address venue) =
                    abi.decode(logs[i].data, (uint256, uint256, address, address));
                executed[n++] = Executed(venue, amountIn, amountOut);
            }
        }
    }

    function _assertLeg(IPropAMMRouter.QuotedLeg memory leg, address venue, uint256 amountIn, uint256 amountOut)
        internal
        pure
    {
        assertEq(leg.venue, venue, "leg venue");
        assertEq(leg.amountIn, amountIn, "leg amountIn");
        assertEq(leg.amountOut, amountOut, "leg amountOut");
    }

    /// @dev Legs must match `Swapped` events one-to-one, in order. A filled
    /// propAMM leg delivers at least its quoted floor, and at most `slack`
    /// above it. The remainder delivers exactly its quote.
    function _assertExecutedAsQuoted(
        IPropAMMRouter.QuotedLeg[] memory legs,
        Executed[] memory executed,
        uint256 quoted,
        uint256 delivered,
        uint256 slack
    ) internal view {
        assertEq(executed.length, legs.length, "one Swapped event per quoted leg");
        uint256 sum;
        for (uint256 i = 0; i < legs.length; i++) {
            assertEq(executed[i].venue, legs[i].venue, "executed venue != quoted venue");
            assertEq(executed[i].amountIn, legs[i].amountIn, "executed amountIn != quoted amountIn");
            if (legs[i].venue == address(uni)) {
                assertEq(i, legs.length - 1, "the Uniswap remainder comes last");
                assertEq(executed[i].amountOut, legs[i].amountOut, "remainder delivered != its quote");
            } else {
                assertGe(executed[i].amountOut, legs[i].amountOut, "propAMM leg under its quoted floor");
                assertLe(executed[i].amountOut - legs[i].amountOut, slack, "propAMM leg far above its quote");
            }
            sum += legs[i].amountOut;
        }
        assertEq(quoted, sum, "amountOut != sum of leg amountOut");
        assertGe(delivered, quoted, "swap delivered less than the quote");
    }

    /// @dev Two propAMM legs that each fill exactly what they were probed at,
    /// plus a Uniswap remainder. Every figure is pinned, then the swap must
    /// execute exactly that plan and deliver exactly the quote, with the quote
    /// passed as `amountOutMin`. The remainder is the quote's last QuoterV2
    /// call, so the recorded pair and fee tier are the remainder's.
    function test_quoteSplit_matchesSwapWithUniswapRemainder() public {
        address a = _fillable(300e18, 315e18); // 1.05
        address b = _capped(500e18, 10_200); // 1.02, probed full point reverts, half fills
        router.setPairFee(address(tin), address(tout), 500);

        (uint256 quoted, IPropAMMRouter.QuotedLeg[] memory legs) = _quote(1000e18);
        assertEq(uni.lastQuoteTokenIn(), address(tin), "remainder quoted with the wrong tokenIn");
        assertEq(uni.lastQuoteTokenOut(), address(tout), "remainder quoted with the wrong tokenOut");
        assertEq(uni.lastQuoteFee(), 500, "remainder quoted at the wrong fee tier");

        assertEq(legs.length, 3);
        _assertLeg(legs[0], a, 300e18, 315e18);
        _assertLeg(legs[1], b, 500e18, 510e18);
        _assertLeg(legs[2], address(uni), 200e18, _uniOut(200e18));
        assertEq(quoted, 315e18 + 510e18 + _uniOut(200e18));

        (uint256 delivered, Executed[] memory executed) = _swap(1000e18, quoted);
        _assertExecutedAsQuoted(legs, executed, quoted, delivered, 0);
        assertEq(delivered, quoted);
    }

    /// @dev The last propAMM leg takes less than its venue was probed at, so
    /// its quote is the probe output pro-rated to the leg. No input is left
    /// for Uniswap, so there is no remainder leg.
    function test_quoteSplit_partialLastLegIsProRated() public {
        address a = _fillable(700e18, 735e18); // 1.05
        address b = _capped(500e18, 10_200); // probed at 500 for 510, placed for 300

        (uint256 quoted, IPropAMMRouter.QuotedLeg[] memory legs) = _quote(1000e18);

        assertEq(legs.length, 2);
        _assertLeg(legs[0], a, 700e18, 735e18);
        _assertLeg(legs[1], b, 300e18, 306e18);
        assertEq(quoted, 1041e18);

        (uint256 delivered, Executed[] memory executed) = _swap(1000e18, quoted);
        _assertExecutedAsQuoted(legs, executed, quoted, delivered, 0);
    }

    function test_quoteSplit_emptyWhitelistQuotesTheWholeOrderOnUniswap() public {
        (uint256 quoted, IPropAMMRouter.QuotedLeg[] memory legs) = _quote(1000e18);

        assertEq(legs.length, 1);
        _assertLeg(legs[0], address(uni), 1000e18, _uniOut(1000e18));
        assertEq(quoted, _uniOut(1000e18));

        (uint256 delivered, Executed[] memory executed) = _swap(1000e18, quoted);
        _assertExecutedAsQuoted(legs, executed, quoted, delivered, 0);
    }

    /// @dev The caller holds nothing and approved nothing, and no leg is
    /// dispatched: every venue here mints its output on `swap`, so a
    /// dispatched leg would show in `totalSupply` and emit `Swapped`.
    function test_quoteSplit_dispatchesNoLegAndNeedsNoApproval() public {
        address a = _fillable(300e18, 315e18);
        address b = _capped(500e18, 10_200);
        assertEq(tin.balanceOf(quoter), 0);

        vm.recordLogs();
        (uint256 quoted,) = _quote(1000e18);

        assertGt(quoted, 0);
        assertEq(_swappedEvents(vm.getRecordedLogs()).length, 0, "quote emitted Swapped");
        assertEq(tin.totalSupply(), 0, "tokenIn minted");
        assertEq(tout.totalSupply(), 0, "tokenOut minted: a leg was dispatched");
        assertEq(tin.balanceOf(a) + tin.balanceOf(b) + tin.balanceOf(address(router)), 0);
    }

    /// @dev Funded as the Kipseli caveat tells callers to, the router must keep
    /// its balance and approve no venue, the Uniswap remainder included. No
    /// `tokenIn` event at all may fire, so an approval reset to zero fails too.
    function test_quoteSplit_fundedRouterKeepsItsBalanceAndApprovesNothing() public {
        address a = _fillable(300e18, 315e18);
        address b = _capped(500e18, 10_200);
        tin.mint(address(router), 1000e18);

        vm.recordLogs();
        (uint256 quoted, IPropAMMRouter.QuotedLeg[] memory legs) = _quote(1000e18);
        Vm.Log[] memory logs = vm.getRecordedLogs();

        for (uint256 i = 0; i < logs.length; i++) {
            assertTrue(logs[i].emitter != address(tin), "quote emitted a tokenIn Transfer or Approval");
        }
        assertGt(quoted, 0);
        assertEq(legs[legs.length - 1].venue, address(uni), "no Uniswap remainder quoted");
        assertEq(tin.balanceOf(address(router)), 1000e18, "quote moved the router's tokenIn");
        assertEq(tin.balanceOf(a) + tin.balanceOf(b) + tin.balanceOf(address(uni)), 0);
        assertEq(tin.allowance(address(router), a), 0);
        assertEq(tin.allowance(address(router), b), 0);
        assertEq(tin.allowance(address(router), address(uni)), 0);
        assertEq(tout.totalSupply(), 0, "tokenOut minted: a leg was dispatched");
    }

    /// @dev A venue whose quote takes the router's `tokenIn` while planning
    /// reverts the quote as it reverts the swap. The router is funded so the
    /// theft succeeds instead of reverting inside the venue's own quote.
    function test_quoteSplit_revertsWhenAVenueQuoteTakesTheRoutersInput() public {
        MockThievingQuoteVenue thief = new MockThievingQuoteVenue();
        thief.configure(address(router), address(tin), 1e18);
        router.addVenue(address(thief));
        tin.mint(address(router), 1000e18);

        vm.prank(quoter);
        vm.expectRevert(QuoteBalanceInvariantViolated.selector);
        router.quoteSplitV1(address(tin), address(tout), 1000e18);
    }

    function test_quoteSplit_worksWhilePaused() public {
        _fillable(300e18, 315e18);
        (uint256 before, IPropAMMRouter.QuotedLeg[] memory legsBefore) = _quote(1000e18);

        router.pause();
        assertTrue(router.paused());
        (uint256 whilePaused, IPropAMMRouter.QuotedLeg[] memory legsPaused) = _quote(1000e18);

        assertEq(legsPaused.length, 2);
        assertEq(whilePaused, before);
        assertEq(abi.encode(legsPaused), abi.encode(legsBefore));
    }

    function test_quoteSplit_revertsOnZeroAmount() public {
        vm.expectRevert(ZeroAmount.selector);
        router.quoteSplitV1(address(tin), address(tout), 0);
    }

    function test_quoteSplit_revertsOnAmountAboveUint128() public {
        uint256 tooBig = uint256(type(uint128).max) + 1;
        vm.expectRevert(abi.encodeWithSelector(AmountTooLarge.selector, tooBig));
        router.quoteSplitV1(address(tin), address(tout), tooBig);
    }

    function test_quoteSplit_revertsOnIdenticalTokens() public {
        vm.expectRevert(IdenticalTokens.selector);
        router.quoteSplitV1(address(tin), address(tin), 1e18);

        vm.expectRevert(IdenticalTokens.selector);
        router.quoteSplitV1(ETH_SENTINEL, WETH, 1e18);

        vm.expectRevert(IdenticalTokens.selector);
        router.quoteSplitV1(WETH, ETH_SENTINEL, 1e18);
    }

    function test_quoteSplit_acceptsAmountAtUint128() public {
        uint256 max = type(uint128).max;
        (uint256 quoted, IPropAMMRouter.QuotedLeg[] memory legs) = router.quoteSplitV1(address(tin), address(tout), max);
        assertEq(legs.length, 1);
        _assertLeg(legs[0], address(uni), max, _uniOut(max));
        assertEq(quoted, _uniOut(max));
    }

    function test_quoteSplit_revertsPastVenueCap() public {
        uint256 n = router.maxSplitVenues() + 1;
        for (uint256 i = 0; i < n; i++) {
            router.addVenue(address(uint160(0xD0000 + i)));
        }
        vm.expectRevert(abi.encodeWithSelector(TooManyVenues.selector, n));
        router.quoteSplitV1(address(tin), address(tout), 1e18);
    }

    /// @dev With the venue cap broken, a call that also breaks the amount or
    /// token check gets the swap's error: amount, then cap, then tokens.
    function test_quoteSplit_checksInTheSwapsOrder() public {
        router.setMaxSplitVenues(0);
        router.addVenue(address(0xD0000));
        uint256 tooBig = uint256(type(uint128).max) + 1;

        vm.expectRevert(ZeroAmount.selector);
        router.swapSplitV1(address(tin), address(tin), 0, 0, recipient, block.timestamp);
        vm.expectRevert(ZeroAmount.selector);
        router.quoteSplitV1(address(tin), address(tin), 0);

        vm.expectRevert(abi.encodeWithSelector(AmountTooLarge.selector, tooBig));
        router.swapSplitV1(address(tin), address(tin), tooBig, 0, recipient, block.timestamp);
        vm.expectRevert(abi.encodeWithSelector(AmountTooLarge.selector, tooBig));
        router.quoteSplitV1(address(tin), address(tin), tooBig);

        vm.expectRevert(abi.encodeWithSelector(TooManyVenues.selector, 1));
        router.swapSplitV1(address(tin), address(tin), 1e18, 0, recipient, block.timestamp);
        vm.expectRevert(abi.encodeWithSelector(TooManyVenues.selector, 1));
        router.quoteSplitV1(address(tin), address(tin), 1e18);
    }

    /// @dev Reporting the priceable legs alone would understate an order whose
    /// remainder cannot be priced, so the QuoterV2 revert surfaces instead.
    function test_quoteSplit_unpriceableRemainderReverts() public {
        _fillable(300e18, 315e18);
        uni.setQuoteRevertAboveSize(500e18);

        vm.expectRevert(bytes("uni: exceeds liquidity"));
        router.quoteSplitV1(address(tin), address(tout), 1000e18);
    }

    /// @dev Uniswap reverts on every quote here, the planner's reference
    /// quote included. With no remainder there is no Uniswap leg to price, so
    /// the quote still succeeds.
    function test_quoteSplit_failingUniswapDoesNotBlockAQuoteWithNoRemainder() public {
        address a = _fillable(1000e18, 1050e18);
        uni.setQuoteRevertAboveSize(0);

        (uint256 quoted, IPropAMMRouter.QuotedLeg[] memory legs) = _quote(1000e18);

        assertEq(legs.length, 1);
        _assertLeg(legs[0], a, 1000e18, 1050e18);
        assertEq(quoted, 1050e18);
    }

    /// @dev The venue probe and the remainder quote must both see WETH, and the
    /// remainder must use the WETH pair's fee tier, not the sentinel's.
    function test_quoteSplit_ethSentinelQuotesAsWeth() public {
        vm.etch(WETH, address(new MockWETH()).code);
        address a = _fillable(300e18, 315e18);
        router.setPairFee(WETH, address(tout), 500);
        router.setPairFee(address(tin), WETH, 100);

        (uint256 viaWethIn, IPropAMMRouter.QuotedLeg[] memory wethInLegs) =
            router.quoteSplitV1(WETH, address(tout), 1000e18);
        vm.expectCall(a, abi.encodeCall(IPropAMMFillable.quoteFillable, (WETH, address(tout), 1000e18)));
        (uint256 viaEthIn, IPropAMMRouter.QuotedLeg[] memory ethInLegs) =
            router.quoteSplitV1(ETH_SENTINEL, address(tout), 1000e18);
        assertEq(uni.lastQuoteTokenIn(), WETH, "ETH-in remainder not quoted as WETH");
        assertEq(uni.lastQuoteFee(), 500, "ETH-in remainder not quoted at the WETH pair's fee");
        assertEq(viaEthIn, viaWethIn);
        assertEq(abi.encode(ethInLegs), abi.encode(wethInLegs));
        assertEq(ethInLegs.length, 2);

        (uint256 viaWethOut, IPropAMMRouter.QuotedLeg[] memory wethOutLegs) =
            router.quoteSplitV1(address(tin), WETH, 1000e18);
        vm.expectCall(a, abi.encodeCall(IPropAMMFillable.quoteFillable, (address(tin), WETH, 1000e18)));
        (uint256 viaEthOut, IPropAMMRouter.QuotedLeg[] memory ethOutLegs) =
            router.quoteSplitV1(address(tin), ETH_SENTINEL, 1000e18);
        assertEq(uni.lastQuoteTokenOut(), WETH, "ETH-out remainder not quoted as WETH");
        assertEq(uni.lastQuoteFee(), 100, "ETH-out remainder not quoted at the WETH pair's fee");
        assertEq(viaEthOut, viaWethOut);
        assertEq(abi.encode(ethOutLegs), abi.encode(wethOutLegs));
    }

    /// @dev Any mix of capped venues and order size: the swap executes the
    /// quoted plan leg for leg and delivers at least the quote. `slack` is 1
    /// wei because only the last propAMM leg can be partial, and pro-rating
    /// `floor(fill * r)` to `leg` lands under `floor(leg * r)` by less than 2.
    function testFuzz_quoteSplit_swapExecutesTheQuotedPlan(
        uint256 amountIn,
        uint256 capA,
        uint256 rateA,
        uint256 capB,
        uint256 rateB
    ) public {
        amountIn = bound(amountIn, 1e6, 100_000e18);
        _capped(bound(capA, 0, 2 * amountIn), bound(rateA, 9_000, 11_000));
        _capped(bound(capB, 0, 2 * amountIn), bound(rateB, 9_000, 11_000));

        (uint256 quoted, IPropAMMRouter.QuotedLeg[] memory legs) = _quote(amountIn);
        (uint256 delivered, Executed[] memory executed) = _swap(amountIn, quoted);

        _assertExecutedAsQuoted(legs, executed, quoted, delivered, 1);
        uint256 allocated;
        for (uint256 i = 0; i < legs.length; i++) {
            allocated += legs[i].amountIn;
        }
        assertEq(allocated, amountIn, "legs do not sum to amountIn");
    }
}
