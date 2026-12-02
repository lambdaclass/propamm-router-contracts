# Runbook: upgrading the router implementation

Steps to move the mainnet `PropAMMRouter` proxy onto a new implementation built from
`main`. Upgrades are on `UPGRADER_ROLE`, which a Safe holds with a 7-day delay, so the
whole process is: build, validate, deploy, then two Safe transactions 7 days apart. This
upgrade also needs one `ADMIN_ROLE` operation on the AccessManager (also schedule, then
execute 7 days later), which can run in parallel with the upgrade.

For the Safe/AccessManager mechanics behind each step, see
[`safe-operations.md`](./safe-operations.md) and [`access-manager.md`](./access-manager.md).

## This upgrade

| | |
|---|---|
| Proxy | `0x4DdF368080CD7946db5b459aD591c350158175e1` |
| AccessManager | `0x9460F7FEF74961D6fA6382d4172dAc7189c141A7` |
| Live implementation | `0x9B59064685ECfe130ac5d02B401e973c9a065858` |
| Live source | `771e928` (audit fixes, #88), solc 0.8.35 |
| New source | `main`: the split merge (#93) plus the `maxSplitVenues` change |
| What it adds | `swapSplitV1`, `swapSplitWithFeeV1`, `isSplitAvailable`, `MAX_LEGS`, `maxSplitVenues`, `setMaxSplitVenues`, `initializeV2` |
| Storage layout | the live one plus one appended slot: `maxSplitVenues` (slot 5, after `_whitelistedVenues`) |
| Initializer call | `initializeV2()` (`upgradeToAndCall(newImpl, 0x5cd8a76b)`): sets `maxSplitVenues = 20`, moves `Initializable` from version 1 to 2 |
| AccessManager changes | `ADMIN_ROLE` maps `setMaxSplitVenues` to `UPGRADER_ROLE` (`setTargetFunctionRole`, 7-day target admin delay). `initializeV2` stays unmapped: it is not `restricted` |
| Delay / expiry | 7 days to become executable, then 1 week to execute |

Why the payload matters: without `initializeV2`, the proxy reads `maxSplitVenues = 0`, so
both split entrypoints revert `TooManyVenues` while any venue is listed. `initializeV2` is
not `restricted`, because a nested `restricted` check would run against its own selector
inside the upgrade's delegatecall and revert. `reinitializer(2)` gates it instead, and it
takes no arguments, so even a stray call can only write `20`, once. Running it as the
upgrade payload closes even that window. `test/PropAMMRouterUpgradeV2.t.sol` rehearses all
of this locally.

## Before you start

- [ ] Decide on audit coverage: both audits predate the split merge, so the split code has
      the Halmos proofs but no external audit.
- [ ] Decide which submodule revisions are canonical. `foundry.lock` and the gitlinks on
      `main` disagree for `forge-std`, `v3-core`, `v3-periphery` and
      `swap-router-contracts`, and `forge build` switches the checkouts to the
      `foundry.lock` revisions. Settle this so the deployed bytecode is reproducible.
- [ ] Know the address of the Safe that holds `UPGRADER_ROLE`, and of the account that
      holds `ADMIN_ROLE` (needed to wire `setMaxSplitVenues`).
- [ ] Have a funded deployer key (any account; it needs no role) and an Etherscan API key.
- [ ] Keep the whitelist at 20 venues or fewer. The live whitelist has 12; after the
      upgrade `maxSplitVenues` is 20, and a 21st venue makes both split entrypoints
      revert `TooManyVenues` until a venue is removed or the cap is raised.

```bash
export RPC_URL=<mainnet rpc>
export PROXY=0x4DdF368080CD7946db5b459aD591c350158175e1
export AM=0x9460F7FEF74961D6fA6382d4172dAc7189c141A7
export OLD_IMPL=0x9B59064685ECfe130ac5d02B401e973c9a065858
export SAFE=<Safe holding UPGRADER_ROLE>
export ADMIN=<account holding ADMIN_ROLE>

# Pre-flight: the Safe holds UPGRADER_ROLE (id 1) with the 7-day delay.
cast call $AM "hasRole(uint64,address)(bool,uint32)" 1 $SAFE --rpc-url $RPC_URL   # true, 604800
# ADMIN holds ADMIN_ROLE (id 0); note its execution delay.
cast call $AM "hasRole(uint64,address)(bool,uint32)" 0 $ADMIN --rpc-url $RPC_URL  # true, <delay>
# The proxy is at Initializable version 1 (low 8 bytes of the ERC-7201 slot).
cast storage $PROXY 0xf0c57e16840df040f15088dc2f81fe391c3923bec73e23a9662efc9c229c6a00 --rpc-url $RPC_URL   # ...01
```

## 1. Build the live version as the validation reference

The upgrade validator compares the new contract against the build of the live one.
Because `PropAMMRouter` changed in place (same name, same file), it needs the old
build-info, not a contract name.

```bash
REF_DIR=$(mktemp -d)/ref
git worktree add --detach "$REF_DIR" 771e928
(cd "$REF_DIR" && git submodule update --init --recursive && forge build --use 0.8.35 --skip test --skip script)
mkdir -p previous-builds && cp -r "$REF_DIR/out/build-info" previous-builds/build-info-v1
git worktree remove --force "$REF_DIR"
```

`--recursive` is required: the `@openzeppelin/contracts/` remapping points into a nested
submodule of `openzeppelin-contracts-upgradeable`, and the build fails without it.
`previous-builds/` is a local artifact; don't commit it.

## 2. Build `main`

```bash
git checkout main && git pull
git submodule update --init --recursive
forge clean && forge build --use 0.8.35

# Guard: the "This upgrade" table assumes src/ differs from the split merge only by the
# maxSplitVenues change: PropAMMRouter.sol, RouterAccessManager.sol, IPropAMMRouter.sol,
# Errors.sol, Events.sol and SplitPlanner.sol. If anything else shows up, re-check the
# storage, initializer and AccessManager claims.
git diff --stat 4c4d3d8 HEAD -- src/
# Exactly one new trailing slot: maxSplitVenues at slot 5.
forge inspect PropAMMRouter storageLayout
```

Always pass `--use 0.8.35`: `foundry.toml` doesn't pin the compiler, and without the
flag Forge picks a newer one. 0.8.35 matches `.tool-versions` and the live implementation.

## 3. Validate upgrade safety

```bash
npx @openzeppelin/upgrades-core@1.48.0 validate out/build-info --contract PropAMMRouter \
  --reference build-info-v1:PropAMMRouter \
  --referenceBuildInfoDirs previous-builds/build-info-v1
```

Expected:

```
 ✔  src/PropAMMRouter.sol:PropAMMRouter (upgrades from build-info-v1:src/PropAMMRouter.sol:PropAMMRouter)

SUCCESS
```

If it reports `Found multiple contracts with name ...`, `out/build-info` holds stale
builds: rerun step 2 (`forge clean` first).

If it reports an initializer error on `initialize` (it is now `reinitializer(2)`, guarded
by `onlyUninitialized`, so fresh deploys land on version 2) or on `initializeV2`, stop and
resolve it before deploying. `Deploy.s.sol` and `Upgrade.s.sol` run the same validation.

## 4. Deploy the new implementation

The constructor takes no arguments, and the account deploying it needs no role.

```bash
forge create src/PropAMMRouter.sol:PropAMMRouter --use 0.8.35 \
  --rpc-url $RPC_URL --private-key $DEPLOYER_KEY --broadcast \
  --verify --etherscan-api-key $ETHERSCAN_API_KEY

export NEW_IMPL=<deployed address>
```

Check it:

```bash
# must be 0x360894a13ba1a3210667c828492db98dca3e2076cc3735a920a3ca505d382bbc
cast call $NEW_IMPL "proxiableUUID()(bytes32)" --rpc-url $RPC_URL
# the split surface exists
cast call $NEW_IMPL "MAX_LEGS()(uint256)" --rpc-url $RPC_URL           # 5
# 0 on the bare implementation: it is never initialized, the proxy gets 20 from initializeV2
cast call $NEW_IMPL "maxSplitVenues()(uint256)" --rpc-url $RPC_URL     # 0
# the implementation's own initializers are disabled: both revert InvalidInitialization
cast call $NEW_IMPL "initializeV2()" --rpc-url $RPC_URL                # reverts 0xf92ee8a9
```

Confirm the source is verified on Etherscan before going further.

## 5. Build the calldata

```bash
export PAYLOAD=$(cast calldata "initializeV2()")   # 0x5cd8a76b
export DATA=$(cast calldata "upgradeToAndCall(address,bytes)" $NEW_IMPL $PAYLOAD)

# raw calldata for the two Safe transactions, if you submit them as custom data
cast calldata "schedule(address,bytes,uint48)" $PROXY $DATA 0
cast calldata "execute(address,bytes)" $PROXY $DATA
```

The AccessManager keys the operation by `(caller, target, data)`. Use these exact bytes
in both Safe transactions, from the same Safe. Don't drop the payload: an
`upgradeToAndCall(newImpl, 0x)` leaves the split capped at 0 (see
[This upgrade](#this-upgrade)).

And the `ADMIN_ROLE` operation that wires `setMaxSplitVenues` to `UPGRADER_ROLE`. Its
target is the AccessManager itself:

```bash
export SEL=$(cast sig "setMaxSplitVenues(uint256)")   # 0x301b3551
export WIRE=$(cast calldata "setTargetFunctionRole(address,bytes4[],uint64)" $PROXY "[$SEL]" 1)

cast calldata "schedule(address,bytes,uint48)" $AM $WIRE 0
cast calldata "execute(address,bytes)" $AM $WIRE
```

Its delay is the longer of `$ADMIN`'s execution delay and the router's target admin delay
(7 days). Mapping a selector the live implementation doesn't have yet is harmless, so it
can be scheduled together with the upgrade. Until it executes, `setMaxSplitVenues` falls
back to `ADMIN_ROLE` and the upgrader Safe cannot schedule it.

## 6. Rehearse on a fork (recommended)

Run the full schedule → wait → execute flow against a mainnet fork before starting the
real 7-day clock. It catches a wrong Safe address or wrong calldata. The same flow, on a
stand-in v1 proxy and manager, is covered by `forge test --match-path
test/PropAMMRouterUpgradeV2.t.sol`.

```bash
anvil --fork-url $RPC_URL &
L=http://localhost:8545

cast rpc anvil_impersonateAccount $SAFE --rpc-url $L
cast rpc anvil_impersonateAccount $ADMIN --rpc-url $L
cast rpc anvil_setBalance $SAFE 0x8AC7230489E80000 --rpc-url $L
cast rpc anvil_setBalance $ADMIN 0x8AC7230489E80000 --rpc-url $L
cast send $AM "schedule(address,bytes,uint48)" $PROXY $DATA 0 --from $SAFE --unlocked --rpc-url $L
cast send $AM "schedule(address,bytes,uint48)" $AM $WIRE 0 --from $ADMIN --unlocked --rpc-url $L
cast rpc evm_increaseTime 604801 --rpc-url $L && cast rpc evm_mine --rpc-url $L   # longer if ADMIN's delay > 7 days
cast send $AM "execute(address,bytes)" $PROXY $DATA --from $SAFE --unlocked --rpc-url $L
cast send $AM "execute(address,bytes)" $AM $WIRE --from $ADMIN --unlocked --rpc-url $L

cast storage $PROXY 0x360894a13ba1a3210667c828492db98dca3e2076cc3735a920a3ca505d382bbc --rpc-url $L   # NEW_IMPL
cast storage $PROXY 0xf0c57e16840df040f15088dc2f81fe391c3923bec73e23a9662efc9c229c6a00 --rpc-url $L   # ...02
cast call $PROXY "maxSplitVenues()(uint256)" --rpc-url $L                                           # 20
cast call $PROXY "isSplitAvailable()(bool)" --rpc-url $L                                            # true
cast call $PROXY "initializeV2()" --from $SAFE --rpc-url $L                                         # reverts 0xf92ee8a9
cast call $AM "getTargetFunctionRole(address,bytes4)(uint64)" $PROXY $SEL --rpc-url $L              # 1
```

Stop anvil when done.

## 7. Safe transaction 1: schedule

| Field | Value |
|---|---|
| To | `$AM` |
| Value | 0 |
| Method | `schedule(address target, bytes data, uint48 when)` |
| `target` | `$PROXY` |
| `data` | `$DATA` |
| `when` | `0` (earliest allowed: now + 7 days) |

Sign to threshold and execute. Then confirm the operation is queued and note when it
becomes executable:

```bash
export OP=$(cast call $AM "hashOperation(address,address,bytes)(bytes32)" $SAFE $PROXY $DATA --rpc-url $RPC_URL)
cast call $AM "getSchedule(bytes32)(uint48)" $OP --rpc-url $RPC_URL   # unix time it becomes executable
```

The pending operation is public from this point (`OperationScheduled` on the manager).

From `$ADMIN`, schedule the wiring the same way, with `target = $AM` and `data = $WIRE`:

| Field | Value |
|---|---|
| To | `$AM` |
| Value | 0 |
| Method | `schedule(address target, bytes data, uint48 when)` |
| `target` | `$AM` |
| `data` | `$WIRE` |
| `when` | `0` (earliest allowed) |

```bash
export WIRE_OP=$(cast call $AM "hashOperation(address,address,bytes)(bytes32)" $ADMIN $AM $WIRE --rpc-url $RPC_URL)
cast call $AM "getSchedule(bytes32)(uint48)" $WIRE_OP --rpc-url $RPC_URL
```

## 8. Wait 7 days

During the wait:

- Don't grow the whitelist past 20 venues (see [Before you start](#before-you-start)).
- If a problem turns up, cancel from the same Safe (or an `ADMIN_ROLE` holder):
  `cancel(address caller, address target, bytes data)` on `$AM` with
  `caller = $SAFE`, `target = $PROXY`, `data = $DATA`.

## 9. Safe transaction 2: execute

Between the ready time and ready time + 1 week. After that the operation expires and
has to be scheduled again.

| Field | Value |
|---|---|
| To | `$AM` |
| Value | 0 |
| Method | `execute(address target, bytes data)` |
| `target` | `$PROXY` |
| `data` | `$DATA` |

It must be sent from the same Safe that scheduled it, with the same `data`.

Once ready, `$ADMIN` executes the wiring: `execute(address target, bytes data)` on `$AM`
with `target = $AM`, `data = $WIRE`. The order relative to the upgrade doesn't matter.

## 10. Post-upgrade checks

```bash
cast storage $PROXY 0x360894a13ba1a3210667c828492db98dca3e2076cc3735a920a3ca505d382bbc --rpc-url $RPC_URL   # NEW_IMPL
cast storage $PROXY 0xf0c57e16840df040f15088dc2f81fe391c3923bec73e23a9662efc9c229c6a00 --rpc-url $RPC_URL   # ...02 (version 2)
cast call $PROXY "maxSplitVenues()(uint256)" --rpc-url $RPC_URL              # 20
cast call $PROXY "isSplitAvailable()(bool)" --rpc-url $RPC_URL               # true
cast call $PROXY "getWhitelistedVenues()(address[])" --rpc-url $RPC_URL     # same 12 venues
cast call $PROXY "paused()(bool)" --rpc-url $RPC_URL                         # false
cast call $PROXY "authority()(address)" --rpc-url $RPC_URL                   # $AM
cast call $PROXY "initializeV2()" --rpc-url $RPC_URL                         # reverts 0xf92ee8a9 (already run)
# after the wiring executes:
cast call $AM "getTargetFunctionRole(address,bytes4)(uint64)" $PROXY $SEL --rpc-url $RPC_URL   # 1
```

If `maxSplitVenues()` reads `0` and the version is still `...01`, the upgrade went out
without its payload. Anyone can complete it by calling `initializeV2()` on the proxy (it
takes no arguments and can only write `20`), so do that at once from any account rather
than waiting on the Safe. Do it before any `setMaxSplitVenues`: until `initializeV2` has
run, anyone calling it would overwrite a cap set in between.

Then run a small live `swapV1` and a small `swapSplitV1` (e.g. 1 USDC → WETH, with
`amountOutMin` set from a `quoteV1` `eth_call` minus a tight slippage) and confirm
both succeed and emit `Swapped`.

## Rollback

- **Immediate containment:** the `GUARDIAN_ROLE` holder calls `pause()` on the proxy.
  It has no delay and stops all swaps; quotes keep working.
- **Revert the code:** the old implementation stays deployed at `$OLD_IMPL`. Rolling
  back is the same flow from step 5 with `NEW_IMPL=$OLD_IMPL` and an **empty** payload
  (`PAYLOAD=0x`), so it also takes 7 days. No migration is needed: v1 code never reads
  the appended `maxSplitVenues` slot, and the `Initializable` version stays at 2, which
  v1's `initialize` (plain `initializer`) also refuses.
- **Re-upgrade after a rollback:** use an **empty** payload, not `initializeV2()`. The
  proxy is already at version 2 with `maxSplitVenues` intact, so `initializeV2` would
  revert and take the whole upgrade down with it.
- **Unpause** after a fix goes through `RESUMER_ROLE` with its delay
  (see [`safe-operations.md`](./safe-operations.md)).

## Record

Fill this in as you go.

| Item | Value |
|---|---|
| `main` commit built | |
| Submodule revisions used | |
| `NEW_IMPL` | |
| Deploy tx | |
| `DATA` | |
| Operation id (`OP`) | |
| Schedule tx (Safe) | |
| Executable at | |
| Execute tx (Safe) | |
| `WIRE` | |
| Wiring operation id (`WIRE_OP`) | |
| Wiring schedule tx (`ADMIN`) | |
| Wiring execute tx (`ADMIN`) | |
| Post-upgrade swap txs | |
