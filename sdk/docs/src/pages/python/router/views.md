# Views

Read-only router state. All views work on read-only clients.

## fallback_swap_router

```python
async def fallback_swap_router(self) -> str
```

The Uniswap fallback "venue" address — dynamic router configuration, which is
why it isn't in the static `PAMMS` mapping.

```python
fallback = await router.fallback_swap_router()
```

**Returns** `str`

## fallback_quoter

```python
async def fallback_quoter(self) -> str
```

The quoter contract used to price the fallback route.

**Returns** `str`

## fallback_fee

```python
async def fallback_fee(self) -> int
```

The global fallback fee tier, in hundredths of a bip (e.g. `3000` = 0.30%).

**Returns** `int`

## get_pair_fee

```python
async def get_pair_fee(self, token_a: str, token_b: str) -> int
```

The raw per-pair fee tier override — `0` means unset. Order-independent:
`get_pair_fee(a, b) == get_pair_fee(b, a)`.

```python
await router.get_pair_fee(USDC, WETH)
```

**Returns** `int`

## resolved_fee

```python
async def resolved_fee(self, token_in: str, token_out: str) -> int
```

The effective Uniswap V3 tier for a pair: the per-pair override if set,
otherwise the global `fallback_fee`.

**Returns** `int`

## is_whitelisted_venue

```python
async def is_whitelisted_venue(self, venue: str) -> bool
```

Whether an address is a whitelisted pAMM. The Uniswap fallback is usable as a
venue without being whitelisted, so this returns `False` for it.

**Returns** `bool`

## get_whitelisted_venues

```python
async def get_whitelisted_venues(self) -> list[str]
```

Every whitelisted pAMM venue (excludes the Uniswap fallback). Order is not
guaranteed.

```python
venues = await router.get_whitelisted_venues()
```

**Returns** `list[str]`

## paused

```python
async def paused(self) -> bool
```

Whether swaps are paused. Quote functions remain callable while paused, except
[`quote_split`](/python/router/quote#quote-split): it simulates the
`whenNotPaused` split entrypoint, so it raises `RevertError` `EnforcedPause()`
while the router is paused.

**Returns** `bool`

## is_split_available

```python
async def is_split_available(self) -> bool
```

Whether the whitelist fits [split swaps](/python/router/swap#split-swaps). It
only compares the whitelist size with `max_split_venues`: `False` once the
whitelist exceeds it, at which point `swapSplitV1` / `swapSplitWithFeeV1`
revert `TooManyVenues` (every other entrypoint is unaffected). It does not
check `paused`: while the router is paused, both split entrypoints revert
`EnforcedPause()` regardless.

```python
if await router.is_split_available():
    tx_hash = await router.swap_split(params)
```

**Returns** `bool`

## max_split_venues

```python
async def max_split_venues(self) -> int
```

The largest whitelist a split swap will plan over (20 by default; settable by
governance).

**Returns** `int`
