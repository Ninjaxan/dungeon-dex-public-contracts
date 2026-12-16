mod audit_fixes;
mod feature_toggle;
mod first_liquidity_lock;
mod protocol_fees;
mod provide_liquidity;
mod queries;
mod rates;
mod stableswap;
mod swap;
mod testing;
mod withdrawals;

mod mock_app;
#[cfg(feature = "injective")]
mod mock_instantiate;
mod store_code;
