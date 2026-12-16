# Terra pair with liquid staking rates

The Dungeon DEX pool pair (1.3.12) for Terra (phoenix-1). StableSwap pools that hold
ampLUNA or boneLUNA price them at the exchange rate of their staking hub, so
LUNA/ampLUNA and LUNA/boneLUNA trade around that rate instead of 1:1.

**Status: not uploaded to any chain, and not reviewed by anyone outside the project yet.**

## What to review

Start with `contracts/pair/src/rates.rs`; its tests are in `contracts/pair/src/tests/rates.rs`.

- The token-to-hub table is fixed in the code. Nobody, including the factory owner, can change it.
- The rate comes from the hub's `{"state":{}}` query (`exchange_rate`) on every swap, deposit and quote.
- Balances and amounts are multiplied by the rate before the curve math, and results are
  divided back, rounded in the pool's favour.
- If the hub fails or reports a rate outside 1 to 100, swaps and deposits fail.
  Withdrawals never read the rate.
- There is no limit on how fast a rate may move. The hub also mints the token, so a
  compromised hub is not something the pool can defend against.
- Messages are unchanged from White Whale's pair, so its factory and router work with it.

| Token | Token contract | Hub |
|---|---|---|
| ampLUNA (Eris) | `terra1ecgazyd0waaj3g7l9cmy5gulhxkps2gmxu9ghducvuypjq68mq2s5lvsct` | `terra10788fkzah89xrdm27zkj5yvhj9x3494lxawzm5qq3vvxcqz2yzaqyd3enk` |
| boneLUNA (BackBone Labs) | `terra17aj4ty4sz4yhgm08na8drc0v03v2jwr3waxcqrwhajj729zhl7zqnpc0ml` | `terra1l2nd99yze5fszmhl5svyh5fky9wm4nz4etlgnztfu4e8809gd52q04n3ea` |

Other differences from White Whale 1.3.8: the first deposit's LP tokens are locked for
24 hours, lopsided stable deposits pay the swap fee on the imbalance, the StableSwap
amplification is bounded, and StableSwap pools need both tokens to have equal decimals.

## Build and test

```sh
cargo test --workspace
cargo test -p dungeon-dex-pair --lib --features osmosis_token_factory
docker run --rm -v "$(pwd)":/code cosmwasm/optimizer:0.16.0
```

The file for Terra is `artifacts/dungeon_dex_pair-terra.wasm`, sha256
`7a695dfd4577eb51bc58f9e4f184dd4adaa64cf480c80d45a6648868152ca7db`.

`tools/wasm-rehearsal` runs that file in the CosmWasm VM with both hubs mocked and checks
its quotes against an independent solver.

## Licence

MIT, from White Whale (`LICENSE`) and Terraswap (`LICENSE-terraswap`).
