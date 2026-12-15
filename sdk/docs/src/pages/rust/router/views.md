# Views

Read-only router state. All views work on read-only clients.

## fallback_swap_router

```rust
pub async fn fallback_swap_router(&self) -> Result<Address>
```

The Uniswap fallback "venue" address — dynamic router configuration, which
is why it isn't in the static `PAMMS` constants.

```rust
let fallback: Address = router.fallback_swap_router().await?;
```

**Returns** `Result<Address>`

## fallback_quoter

```rust
pub async fn fallback_quoter(&self) -> Result<Address>
```

The quoter contract used to price the fallback route.

**Returns** `Result<Address>`

## fallback_fee

```rust
pub async fn fallback_fee(&self) -> Result<u32>
```

The global fallback fee tier, in hundredths of a bip (e.g. `3000` = 0.30%).

**Returns** `Result<u32>`

## get_pair_fee

```rust
pub async fn get_pair_fee(&self, token_a: Address, token_b: Address) -> Result<u32>
```

The raw per-pair fee tier override — `0` means unset. Order-independent:
`get_pair_fee(a, b) == get_pair_fee(b, a)`.

```rust
let fee: u32 = router.get_pair_fee(USDC, WETH).await?;
```

**Returns** `Result<u32>`

## resolved_fee

```rust
pub async fn resolved_fee(&self, token_in: Address, token_out: Address) -> Result<u32>
```

The effective Uniswap V3 tier for a pair: the per-pair override if set,
otherwise the global `fallback_fee`.

**Returns** `Result<u32>`

## is_whitelisted_venue

```rust
pub async fn is_whitelisted_venue(&self, venue: Address) -> Result<bool>
```

Whether an address is a whitelisted pAMM. The Uniswap fallback is usable as
a venue without being whitelisted, so this returns `false` for it.

**Returns** `Result<bool>`

## get_whitelisted_venues

```rust
pub async fn get_whitelisted_venues(&self) -> Result<Vec<Address>>
```

Every whitelisted pAMM venue (excludes the Uniswap fallback). Order is not
guaranteed.

```rust
let venues: Vec<Address> = router.get_whitelisted_venues().await?;
```

**Returns** `Result<Vec<Address>>`

## paused

```rust
pub async fn paused(&self) -> Result<bool>
```

Whether swaps are paused. Quote functions remain callable while paused,
except [`quote_split`](/rust/router/quote#quote-split): it simulates a
`whenNotPaused` swap entrypoint, so it fails with `EnforcedPause()`.

**Returns** `Result<bool>`

## is_split_available

```rust
pub async fn is_split_available(&self) -> Result<bool>
```

Whether the whitelist fits within `max_split_venues()`: `false` once it has
grown past it, at which point [split swaps](/rust/router/swap#split-swaps)
revert `TooManyVenues`. Every other entrypoint is unaffected. It only compares
those two sizes: while the router is paused, both split entrypoints revert
`EnforcedPause()` regardless (check [`paused`](#paused)).

**Returns** `Result<bool>`

## max_split_venues

```rust
pub async fn max_split_venues(&self) -> Result<U256>
```

The largest whitelist a split swap will plan over (20 by default, set by the
router's admin).

**Returns** `Result<U256>`
