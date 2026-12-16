#[cfg(not(feature = "library"))]
use cosmwasm_std::entry_point;
#[cfg(feature = "osmosis")]
use cosmwasm_std::Addr;
use cosmwasm_std::{
    to_json_binary, Binary, Deps, DepsMut, Env, MessageInfo, Reply, Response, StdError, StdResult,
};
use cw2::{get_contract_version, set_contract_version};
use protobuf::Message;
use semver::Version;

use dungeon_dex_std::pool_network::asset::{AssetInfoRaw, PairInfoRaw, PairType};
use dungeon_dex_std::pool_network::pair::{
    Config, ExecuteMsg, FeatureToggle, InstantiateMsg, MigrateMsg, QueryMsg,
};

use crate::error::ContractError;
use crate::response::MsgInstantiateContractResponse;
use crate::state::{
    ALL_TIME_BURNED_FEES, ALL_TIME_COLLECTED_PROTOCOL_FEES, COLLECTED_PROTOCOL_FEES, CONFIG,
    PAIR_INFO,
};
use crate::{commands, helpers, queries};

// version info for migration info
const CONTRACT_NAME: &str = "white_whale-pool";
const CONTRACT_VERSION: &str = env!("CARGO_PKG_VERSION");

pub const INSTANTIATE_REPLY_ID: u64 = 1;

/// Bounds for the StableSwap amplification factor. `amp = 0` makes `compute_d` panic
/// (`ann - 1` underflows) and very large values overflow the invariant math.
/// Keep in sync with the factory's copy of these bounds.
pub const MIN_STABLESWAP_AMP: u64 = 1;
pub const MAX_STABLESWAP_AMP: u64 = 1_000_000;

/// Validates StableSwap-specific parameters. No-op for ConstantProduct pairs.
///
/// LP minting for StableSwap deposits computes D over raw (non decimal-normalized)
/// amounts while swaps normalize decimals, so assets with different decimals would
/// let depositors mint mispriced LP. Until deposits are normalized, StableSwap pairs
/// are restricted to assets with identical decimals.
/// Unbalanced StableSwap deposits pay a Curve-style imbalance fee, see
/// [helpers::compute_lp_mint_amount_for_stableswap_deposit].
pub fn validate_stableswap_params(
    pair_type: &PairType,
    asset_decimals: [u8; 2],
) -> Result<(), ContractError> {
    if let PairType::StableSwap { amp } = pair_type {
        if !(MIN_STABLESWAP_AMP..=MAX_STABLESWAP_AMP).contains(amp) {
            return Err(ContractError::InvalidStableSwapAmp {
                amp: *amp,
                min: MIN_STABLESWAP_AMP,
                max: MAX_STABLESWAP_AMP,
            });
        }
        if asset_decimals[0] != asset_decimals[1] {
            return Err(ContractError::StableSwapDecimalsMismatch {
                decimals_0: asset_decimals[0],
                decimals_1: asset_decimals[1],
            });
        }
    }
    Ok(())
}

#[cfg_attr(not(feature = "library"), entry_point)]
pub fn instantiate(
    deps: DepsMut,
    env: Env,
    info: MessageInfo,
    msg: InstantiateMsg,
) -> Result<Response, ContractError> {
    set_contract_version(deps.storage, CONTRACT_NAME, CONTRACT_VERSION)?;

    validate_stableswap_params(&msg.pair_type, msg.asset_decimals)?;

    let pair_info: &PairInfoRaw = &PairInfoRaw {
        contract_addr: deps.api.addr_canonicalize(env.contract.address.as_str())?,
        liquidity_token: AssetInfoRaw::NativeToken {
            denom: "".to_string(),
        },
        asset_infos: [
            msg.asset_infos[0].to_raw(deps.api)?,
            msg.asset_infos[1].to_raw(deps.api)?,
        ],
        asset_decimals: msg.asset_decimals,
        pair_type: msg.pair_type.clone(),
    };

    PAIR_INFO.save(deps.storage, pair_info)?;

    let asset_info_0 = pair_info.asset_infos[0].to_normal(deps.api)?;
    let asset_info_1 = pair_info.asset_infos[1].to_normal(deps.api)?;

    let asset0_label = asset_info_0.clone().get_label(&deps.as_ref())?;
    let asset1_label = asset_info_1.clone().get_label(&deps.as_ref())?;
    let lp_token_name = format!("{asset0_label}-{asset1_label}-LP");

    // check the fees are valid
    msg.pool_fees.is_valid()?;

    #[cfg(not(feature = "osmosis"))]
    let config = Config {
        owner: deps.api.addr_validate(info.sender.as_str())?,
        fee_collector_addr: deps.api.addr_validate(msg.fee_collector_addr.as_str())?,
        pool_fees: msg.pool_fees.clone(),
        feature_toggle: FeatureToggle {
            withdrawals_enabled: true,
            deposits_enabled: true,
            swaps_enabled: true,
        },
    };

    #[cfg(feature = "osmosis")]
    let config = Config {
        owner: deps.api.addr_validate(info.sender.as_str())?,
        fee_collector_addr: deps.api.addr_validate(msg.fee_collector_addr.as_str())?,
        pool_fees: msg.pool_fees.clone(),
        feature_toggle: FeatureToggle {
            withdrawals_enabled: true,
            deposits_enabled: true,
            swaps_enabled: true,
        },
        cosmwasm_pool_interface: Addr::unchecked(""),
    };

    CONFIG.save(deps.storage, &config)?;

    // Instantiate the collected protocol fees
    helpers::instantiate_fees(
        deps.storage,
        asset_info_0.clone(),
        asset_info_1.clone(),
        COLLECTED_PROTOCOL_FEES,
    )?;
    helpers::instantiate_fees(
        deps.storage,
        asset_info_0.clone(),
        asset_info_1.clone(),
        ALL_TIME_COLLECTED_PROTOCOL_FEES,
    )?;
    helpers::instantiate_fees(
        deps.storage,
        asset_info_0,
        asset_info_1,
        ALL_TIME_BURNED_FEES,
    )?;

    helpers::create_lp_token(deps, &env, &msg, &lp_token_name)
}

#[cfg_attr(not(feature = "library"), entry_point)]
pub fn execute(
    deps: DepsMut,
    env: Env,
    info: MessageInfo,
    msg: ExecuteMsg,
) -> Result<Response, ContractError> {
    match msg {
        ExecuteMsg::Receive(msg) => commands::receive_cw20(deps, env, info, msg),
        ExecuteMsg::ProvideLiquidity {
            assets,
            slippage_tolerance,
            receiver,
        } => commands::provide_liquidity(deps, env, info, assets, slippage_tolerance, receiver),
        ExecuteMsg::WithdrawLiquidity {} => {
            // Audit 2026-12-11: the withdrawal switch also covers native LP withdrawals.
            if !CONFIG
                .load(deps.storage)?
                .feature_toggle
                .withdrawals_enabled
            {
                return Err(ContractError::OperationDisabled(
                    "withdraw_liquidity".to_string(),
                ));
            }

            // validate that the asset sent is the token factory LP token
            let pair_info = PAIR_INFO.load(deps.storage)?;
            let lp_token_denom = match pair_info.liquidity_token {
                AssetInfoRaw::Token { .. } => String::new(),
                AssetInfoRaw::NativeToken { denom } => denom,
            };

            if info.funds.len() != 1 || info.funds[0].denom != lp_token_denom {
                return Err(ContractError::AssetMismatch {});
            }

            commands::withdraw_liquidity(deps, env, info.sender, info.funds[0].amount)
        }
        ExecuteMsg::Swap {
            offer_asset,
            belief_price,
            max_spread,
            to,
        } => {
            // check if the swap feature is enabled
            let feature_toggle: FeatureToggle = CONFIG.load(deps.storage)?.feature_toggle;
            if !feature_toggle.swaps_enabled {
                return Err(ContractError::OperationDisabled("swap".to_string()));
            }

            if !offer_asset.is_native_token() {
                return Err(ContractError::Unauthorized {});
            }

            let to_addr = if let Some(to_addr) = to {
                Some(deps.api.addr_validate(&to_addr)?)
            } else {
                None
            };

            commands::swap(
                deps,
                env,
                info.clone(),
                info.sender,
                offer_asset,
                belief_price,
                max_spread,
                to_addr,
            )
        }
        #[cfg(feature = "osmosis")]
        ExecuteMsg::UpdateConfig {
            owner,
            fee_collector_addr,
            pool_fees,
            feature_toggle,
            cosmwasm_pool_interface,
        } => commands::update_config(
            deps,
            info,
            owner,
            fee_collector_addr,
            pool_fees,
            feature_toggle,
            cosmwasm_pool_interface,
        ),
        #[cfg(not(feature = "osmosis"))]
        ExecuteMsg::UpdateConfig {
            owner,
            fee_collector_addr,
            pool_fees,
            feature_toggle,
        } => commands::update_config(
            deps,
            info,
            owner,
            fee_collector_addr,
            pool_fees,
            feature_toggle,
            None,
        ),
        ExecuteMsg::CollectProtocolFees {} => commands::collect_protocol_fees(deps),
        ExecuteMsg::ClaimLockedLiquidity {} => commands::claim_locked_liquidity(deps, env),
    }
}

/// This just stores the result for future query
#[cfg_attr(not(feature = "library"), entry_point)]
pub fn reply(deps: DepsMut, _env: Env, msg: Reply) -> StdResult<Response> {
    let data = msg.result.unwrap().data.unwrap();
    let res: MsgInstantiateContractResponse =
        Message::parse_from_bytes(data.as_slice()).map_err(|_| {
            StdError::parse_err("MsgInstantiateContractResponse", "failed to parse data")
        })?;
    let liquidity_token = res.address;

    let api = deps.api;
    PAIR_INFO.update(deps.storage, |mut meta| -> StdResult<_> {
        meta.liquidity_token = AssetInfoRaw::Token {
            contract_addr: api.addr_canonicalize(&liquidity_token)?,
        };
        Ok(meta)
    })?;

    Ok(Response::new().add_attribute("liquidity_token_addr", liquidity_token))
}

#[cfg_attr(not(feature = "library"), entry_point)]
pub fn query(deps: Deps, _env: Env, msg: QueryMsg) -> Result<Binary, ContractError> {
    match msg {
        QueryMsg::Pair {} => Ok(to_json_binary(&queries::query_pair_info(deps)?)?),
        QueryMsg::Pool {} => Ok(to_json_binary(&queries::query_pool(deps)?)?),
        QueryMsg::Simulation { offer_asset } => Ok(to_json_binary(&queries::query_simulation(
            deps,
            offer_asset,
        )?)?),
        QueryMsg::ReverseSimulation { ask_asset } => Ok(to_json_binary(
            &queries::query_reverse_simulation(deps, ask_asset)?,
        )?),
        QueryMsg::Config {} => Ok(to_json_binary(&queries::query_config(deps)?)?),
        QueryMsg::ProtocolFees { asset_id, all_time } => Ok(to_json_binary(&queries::query_fees(
            deps,
            asset_id,
            all_time,
            COLLECTED_PROTOCOL_FEES,
            Some(ALL_TIME_COLLECTED_PROTOCOL_FEES),
        )?)?),
        QueryMsg::BurnedFees { asset_id } => Ok(to_json_binary(&queries::query_fees(
            deps,
            asset_id,
            None,
            ALL_TIME_BURNED_FEES,
            None,
        )?)?),
        QueryMsg::LockedLiquidity {} => {
            Ok(to_json_binary(&queries::query_locked_liquidity(deps)?)?)
        }
    }
}

#[cfg(not(tarpaulin_include))]
#[cfg_attr(not(feature = "library"), entry_point)]
pub fn migrate(mut deps: DepsMut, _env: Env, _msg: MigrateMsg) -> Result<Response, ContractError> {
    use crate::migrations;
    use dungeon_dex_std::migrate_guards::check_contract_name;

    check_contract_name(deps.storage, CONTRACT_NAME.to_string())?;

    let version: Version = CONTRACT_VERSION.parse()?;
    let storage_version: Version = get_contract_version(deps.storage)?.version.parse()?;

    if storage_version >= version {
        return Err(ContractError::MigrateInvalidVersion {
            current_version: storage_version,
            new_version: version,
        });
    }

    #[cfg(feature = "injective")]
    if storage_version <= Version::parse("1.1.0")? {
        migrations::migrate_to_v13x(deps.branch())?;
    }

    #[cfg(all(not(feature = "injective"), not(feature = "osmosis")))]
    if storage_version <= Version::parse("1.0.4")? {
        migrations::migrate_to_v110(deps.branch())?;
    } else if storage_version == Version::parse("1.1.0")? {
        migrations::migrate_to_v120(deps.branch())?;
    }
    #[cfg(all(not(feature = "injective"), not(feature = "osmosis")))]
    if storage_version == Version::parse("1.2.0")? {
        migrations::migrate_to_v130(deps.branch())?;
    }
    #[cfg(feature = "osmosis")]
    if storage_version < Version::parse("1.3.4")? {
        migrations::migrate_to_v135(deps.branch())?;
    }

    set_contract_version(deps.storage, CONTRACT_NAME, CONTRACT_VERSION)?;
    Ok(Response::default())
}
