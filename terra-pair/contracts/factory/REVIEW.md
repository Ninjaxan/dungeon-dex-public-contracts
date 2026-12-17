# Terra pool factory 1.3.0: review notes

Lets anyone open a constant-product pool on the Dungeon DEX factory on phoenix-1. The live factory
(`terra1fdmuetmu6mn832y9vd95pfdp7shtc62fjcj9pwd9g0uall2h2f2q8nd4y5`, code 3173, White Whale 1.2.5) only lets its owner do that.

- Wasm: `dungeon_dex_factory.wasm`, sha256 `7d91065d39562e0cf96e23219de8de80434f455e9e293a2dc2fe549da7932553`
- Build, from `terra-pair/`: `docker run --rm -v "$(pwd)":/code cosmwasm/optimizer:0.16.0`

## What a stranger can do
- `create_pair`: constant product only, total fee at most 1 %, protocol fee at least 0.1 %, token factory LP only.
  All attached coins go to the pair, which pays Terra's 10 LUNA denom fee.
- `add_native_token_decimals`: only for a denom that is not registered, with a unit of it attached, at most 18 decimals.

Everything else is owner only.

## Upgrade
`migrate {}` accepts `white_whale-pool_factory` 1.2.5. It rewrites two entries: `config` (adds a zero
`pair_creation_fee`) and `contract_info`. Pools, deposits, pair code id (3435), router and owner do not change.

## Known limits
- One pool per token pair. A stranger can open a pair first, with fees up to 1 %, or register a new denom with wrong
  decimals. Constant-product pricing does not use decimals. The owner can change a pool's fees, correct a denom, or
  remove a pair from the list so it can be opened again (the removed pool keeps its funds and withdrawals).
- A pool says nothing about its tokens. The site labels unlisted ones.

## Where to look
`contracts/factory/src`: `contract.rs` (execute, migrate), `commands.rs` (`validate_permissionless_denom`,
`validate_permissionless_pair_params`), `migrations.rs` (`add_pair_creation_fee`).

`tools/wasm-rehearsal/src/bin/factory.rs` upgrades a copy of the live state in the CosmWasm VM, opens pools as a
stranger and hands the result to the live pair wasm.
