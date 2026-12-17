# Dungeon DEX contracts

CosmWasm contracts behind the Dungeon DEX on the dungeon-1 chain: the AMM pools
and their fees, liquidity incentives, the swap router, and the Bitcoin bridge.
A patch to the Hyperlane warp route contract is included as a diff against
upstream.

## Layout

| Folder | What it is |
|---|---|
| `white-whale-core/` | The White Whale (Migaloo) AMM contracts with the changes Dungeon runs. Its own Cargo workspace. |
| `dungeon/` | Contracts written for Dungeon: router and Bitcoin bridge. Its own Cargo workspace. |
| `terra-pair/` | Pool pair for Terra that prices ampLUNA and boneLUNA at their staking rate, and a pool factory that lets anyone open a pool. Not deployed. Its own Cargo workspace. |
| `hyperlane-warp/` | A patch for the native warp route contract of cw-hyperlane, and the upstream commit it applies to. |

## Deployed 2026-12-11: security audit fixes

The fixes for the 12-11 external audit are live on dungeon-1 and on Cosmos Hub
(cosmoshub-4). Every hash below is the `data_hash` the chain reports for that
code id; each one was built with `cosmwasm/optimizer` from the commit named, and
anyone can rebuild and compare. Every contract that ran the old code was upgraded,
and the upgrade admin of all of them is the project's cold key.

dungeon-1, built from `9112d09` (optimizer 0.17.0):

| Code id | Contract | Version | sha256 |
|---|---|---|---|
| 241 | Incentive (31 contracts) | 1.0.15 | `78f80868…a072a399` |
| 240 | Pool pair (25 pools) | 1.3.9 | `66ed39b1…b7e52ce8` |
| 238 | Fee collector | 1.4.2 | `a45b0d41…907bfd36` |
| 237 | Swap router | 1.1.3 | `5aaac85d…b667c71d` |
| 236 | Fee distributor | 0.9.7 | `7bba9bc0…01d8cb81` |
| 235 | Bonding (whale lair) | 0.9.5 | `1be5c6dd…06d5d45e` |
| 234 | Incentive factory | 1.0.6 | `b5b02b97…7f1ab33a` |
| 233 | Frontend helper | 1.0.2 | `c6c5cda3…e9611023` |

Cosmos Hub, built from `65e0278` (optimizer 0.17.0) unless noted:

| Code id | Contract | Version | sha256 |
|---|---|---|---|
| 890 | Incentive (16 contracts) | 1.0.16 | `f622ecff…79270dec` |
| 889 | Incentive factory | 1.0.7 | `7d0c6a7c…ad8b9bb8` (from `42d3d27`) |
| 892 | Swap router | 1.1.3 | `5aaac85d…b667c71d` |
| 893 | Fee collector | 1.4.3 | `421a7977…085fd28c` |
| 894 | Fee distributor | 0.9.7 | `7bba9bc0…01d8cb81` |
| 895 | Bonding (whale lair) | 0.9.5 | `1be5c6dd…06d5d45e` |
| 896 | Frontend helper | 1.0.2 | `c6c5cda3…e9611023` |
| 891 | Pool pair (16 pools) | 1.3.11 | `1d3799e8…7e690bd4`, source not in this repository |
| 897 | Order book (2 contracts) | 0.2.2 | `f69e30c6…9c2ee485`, source not in this repository |
| 898 | Hourglass token sale (2 contracts) | 2.0.1 | `84217df6…fa466f94` (optimizer 0.16.0), source not in this repository |

The Hub pools, order book and Hourglass upgrades also moved each contract's
stored admin and fee recipient to the cold key.

## Contracts

Code ids come from the project's deployment records. "Source matches chain" means
the source in this repository was built and the wasm hash was compared with the
`data_hash` the chain reports at `https://api.dungeongames.io/cosmwasm/wasm/v1/code/<id>`.
No contract was rebuilt for this release, so every row says what is known and
nothing more. Where a wasm file built earlier from this source has the same hash
as the chain, the row says so; anyone can confirm it by building with the
CosmWasm optimizer and comparing hashes.

| Contract | Folder | Purpose | Code id | Source matches chain |
|---|---|---|---|---|
| Pool factory | `white-whale-core/.../pool-network/terraswap_factory` | Creates pool pairs and their LP tokens | 160 | Not verified (no rebuild) |
| Pool pair | `white-whale-core/.../pool-network/terraswap_pair` | Constant-product and stableswap pools | Not listed | No. Live pairs run upstream White Whale 1.3.8; this tree carries a 1.3.9 change that is not deployed |
| Swap router (White Whale) | `white-whale-core/.../pool-network/terraswap_router` | Multi-hop swaps across White Whale pools | Not listed | Not verified |
| Frontend helper | `white-whale-core/.../pool-network/frontend_helper` | Deposit-and-stake helper for the site | Not listed | Not verified |
| Incentive factory | `white-whale-core/.../pool-network/incentive_factory` | Creates incentive contracts for LP tokens | Not listed | Not verified |
| Incentive | `white-whale-core/.../pool-network/incentive` | Liquidity incentive flows for one LP token (v1.0.14) | 230 | Yes, by an earlier build of this source (`4394f4dd…19e84`) |
| Fee collector | `white-whale-core/.../fee_collector` | Collects protocol fees from pools and vaults | Not listed | Not verified |
| Fee distributor | `white-whale-core/.../fee_distributor` | Pays collected fees to bonders by epoch | 119 | Yes, by an earlier build of this source (`9a7408e7…832d2`) |
| Bonding (whale lair) | `white-whale-core/.../whale_lair` | Bonding of LP and native tokens for fee rewards | 120 | Yes, by an earlier build of this source (`2f275570…a3218`) |
| Vault, vault factory, vault router | `white-whale-core/.../vault-network/*` | Flash-loan vaults | Not listed | Not verified |
| Epoch manager | `white-whale-core/.../epoch-manager` | Epoch timing for fee distribution | Not listed | Not verified |
| Dungeon router | `dungeon/contracts/router` | Multi-hop swap router for the Dungeon DEX | Not listed | No. An earlier build of this source matches no code on chain |
| BTC SPV light client | `dungeon/contracts/btc-spv-light-client` | Stores and checks Bitcoin block headers | Not listed | Not verified |
| wBTC mint | `dungeon/contracts/wbtc-mint` | Mints wBTC against proven Bitcoin deposits; burns it for withdrawals | 227 live (earlier: 110, 121, 122) | No. An earlier build of this source matches code 123, not the live 227 |
| Bridge bond | `dungeon/contracts/bridge-bond` | DGN bonds that cap how much BTC the bridge may hold | Not listed | Not verified |
| DGN burner | `dungeon/contracts/dgn-burner` | Burns DGN sent to it | Not listed | Not verified |
| Warp route (native) | `hyperlane-warp/` patch | Hyperlane warp route for DGN; the patch requires a 32-byte recipient | 229 | Not verified. The live code was built elsewhere with optimizer 0.16.1 (`87eddddd…52e7b`); that build was not reproduced here |

Also included: `terraswap_token` (the CW20 LP token), `stableswap_3pool`
(three-asset stable pool), the shared `packages/white-whale-std` types, and the
test helpers `fee-distributor-mock` and `packages/white-whale-testing`.

## Live contracts whose source is not in this repository

| Contract | Code id | Note |
|---|---|---|
| xDGN | 193 | Source not included |
| Order book (CLOB) | 196 | Source not included |
| Limit orders | 77 | Source not included |
| Incentive v1.0.12 | 182 | Source not included |
| Incentive (other build) | 192 | Source not included |
| Incentive (older) | 181 | Source not included |
| Dungeon router | unknown | The live router's code id and source are not confirmed |

## Building and testing

Rust stable with the `wasm32-unknown-unknown` target.

```sh
cd dungeon && cargo test --workspace
cd white-whale-core && cargo test --workspace
cd terra-pair && cargo test --workspace
```

Release wasm files should be built with the CosmWasm optimizer
(`cosmwasm/optimizer`) so the hashes can be compared with the chain.

The warp patch applies to cw-hyperlane at the commit in `hyperlane-warp/BASE_COMMIT`:

```sh
git clone https://github.com/many-things/cw-hyperlane && cd cw-hyperlane
git checkout <commit from BASE_COMMIT>
git apply ../hyperlane-warp/warp-native-recipient-length.patch
```

## Licences

| Part | Licence |
|---|---|
| `white-whale-core/` | MIT, see `white-whale-core/LICENSE`. `pool-network/` also carries the Terraswap MIT licence in `pool-network/LICENSE`. |
| `terra-pair/` | MIT, see `terra-pair/LICENSE` and `terra-pair/LICENSE-terraswap`. |
| `hyperlane-warp/` | cw-hyperlane is Apache-2.0 (declared in its Cargo.toml). |
| `dungeon/contracts/router` | MIT (declared in its Cargo.toml). |
| `dungeon/contracts/btc-spv-light-client`, `wbtc-mint`, `bridge-bond`, `dgn-burner` | Apache-2.0, see `dungeon/LICENSE`. |

## Security

See `SECURITY.md`.
