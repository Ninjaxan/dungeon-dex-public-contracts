# TerraSwap Factory

Migaloo's factory contract is used to create pair (pool) contracts. Pools are comprised of two tokens, which can be either
native, ibc or cw20 tokens. Once a pool is created it's stored in state, meaning the factory acts as a pool registry,
which can be queried for reference.

Anyone can open a constant-product pool. Every other message is limited to the owner, except registering a new denom.
See [REVIEW.md](REVIEW.md).

To find out more about the factory contract, refer to the [Migaloo docs](https://ww0-1.gitbook.io/migaloo-docs/liquidity-hub/overview-1/terraswap-factory).
