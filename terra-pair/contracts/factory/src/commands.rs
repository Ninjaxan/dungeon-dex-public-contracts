use cosmwasm_std::{
    coin, to_json_binary, wasm_execute, BankMsg, Coin, CosmosMsg, Decimal, DepsMut, Env,
    MessageInfo, ReplyOn, Response, Storage, SubMsg, Uint128, WasmMsg,
};

use dungeon_dex_std::pool_network;
use dungeon_dex_std::pool_network::asset::{AssetInfo, PairType};
use dungeon_dex_std::pool_network::pair::{
    FeatureToggle, InstantiateMsg as PairInstantiateMsg, MigrateMsg as PairMigrateMsg, PoolFee,
};
use dungeon_dex_std::pool_network::trio::{
    FeatureToggle as TrioFeatureToggle, InstantiateMsg as TrioInstantiateMsg,
    MigrateMsg as TrioMigrateMsg, PoolFee as TrioPoolFee, RampAmp,
};
use dungeon_dex_std::pool_network::{pair, trio};

use crate::contract::{CREATE_PAIR_RESPONSE, CREATE_TRIO_RESPONSE};
use crate::error::ContractError;
use crate::state::{
    add_allow_native_token, pair_key, trio_key, Config, PermissionlessPairPolicy, TmpPairInfo,
    TmpTrioInfo, ALLOW_NATIVE_TOKENS, CONFIG, PAIRS, PERMISSIONLESS_POLICY, TMP_PAIR_INFO,
    TMP_TRIO_INFO, TRIOS,
};

/// Updates the contract's [Config]
pub fn update_config(
    deps: DepsMut,
    owner: Option<String>,
    fee_collector_addr: Option<String>,
    token_code_id: Option<u64>,
    pair_code_id: Option<u64>,
    trio_code_id: Option<u64>,
    pair_creation_fee: Option<Coin>,
) -> Result<Response, ContractError> {
    let mut config: Config = CONFIG.load(deps.storage)?;

    if let Some(owner) = owner {
        // validate address format
        let _ = deps.api.addr_validate(&owner)?;

        config.owner = deps.api.addr_canonicalize(&owner)?;
    }

    if let Some(token_code_id) = token_code_id {
        config.token_code_id = token_code_id;
    }

    if let Some(pair_code_id) = pair_code_id {
        config.pair_code_id = pair_code_id;
    }

    if let Some(trio_code_id) = trio_code_id {
        config.trio_code_id = trio_code_id;
    }

    if let Some(fee_collector_addr) = fee_collector_addr {
        config.fee_collector_addr = deps.api.addr_validate(fee_collector_addr.as_str())?;
    }

    if let Some(pair_creation_fee) = pair_creation_fee {
        config.pair_creation_fee = pair_creation_fee;
    }

    CONFIG.save(deps.storage, &config)?;

    Ok(Response::new().add_attribute("action", "update_config"))
}

#[allow(unused_variables)]
/// Updates a pair config
pub fn update_pair_config(
    deps: DepsMut,
    pair_addr: String,
    owner: Option<String>,
    fee_collector_addr: Option<String>,
    pool_fees: Option<PoolFee>,
    feature_toggle: Option<FeatureToggle>,
    cosmwasm_pool_interface: Option<String>,
) -> Result<Response, ContractError> {
    #[cfg(not(feature = "osmosis"))]
    let msg = pool_network::pair::ExecuteMsg::UpdateConfig {
        owner,
        fee_collector_addr,
        pool_fees,
        feature_toggle,
    };

    #[cfg(feature = "osmosis")]
    let msg = pool_network::pair::ExecuteMsg::UpdateConfig {
        owner,
        fee_collector_addr,
        pool_fees,
        feature_toggle,
        cosmwasm_pool_interface,
    };

    Ok(Response::default()
        .add_message(wasm_execute(
            deps.api.addr_validate(&pair_addr)?.to_string(),
            &msg,
            vec![],
        )?)
        .add_attribute("action", "update_pair_config"))
}

/// Bounds for the StableSwap amplification factor (audit A-4). Mirrors the pair contract's
/// `MIN_STABLESWAP_AMP` / `MAX_STABLESWAP_AMP`, which is the authoritative check.
pub const MIN_STABLESWAP_AMP: u64 = 1;
pub const MAX_STABLESWAP_AMP: u64 = 1_000_000;

/// Restrictions applied to `CreatePair` when the sender is not the factory owner:
/// only ConstantProduct pairs, with a total fee of at most `policy.max_total_fee` and a
/// protocol fee of at least `policy.min_protocol_fee`.
pub fn validate_permissionless_pair_params(
    policy: &PermissionlessPairPolicy,
    pool_fees: &PoolFee,
    pair_type: &PairType,
) -> Result<(), ContractError> {
    if !matches!(pair_type, PairType::ConstantProduct) {
        return Err(ContractError::StableSwapPairOwnerOnly {});
    }

    let total_fee = pool_fees.aggregate()?;
    if total_fee > policy.max_total_fee {
        return Err(ContractError::PermissionlessPoolFeeTooHigh {
            total_fee: total_fee.to_string(),
            max_fee: policy.max_total_fee.to_string(),
        });
    }

    if pool_fees.protocol_fee.share < policy.min_protocol_fee {
        return Err(ContractError::PermissionlessProtocolFeeTooLow {
            protocol_fee: pool_fees.protocol_fee.share.to_string(),
            min_protocol_fee: policy.min_protocol_fee.to_string(),
        });
    }

    Ok(())
}

/// Updates the [PermissionlessPairPolicy] (owner only; the caller checks ownership).
pub fn update_permissionless_pair_policy(
    deps: DepsMut,
    max_total_fee: Decimal,
    min_protocol_fee: Decimal,
) -> Result<Response, ContractError> {
    if max_total_fee >= Decimal::percent(100)
        || min_protocol_fee >= Decimal::percent(100)
        || min_protocol_fee > max_total_fee
    {
        return Err(ContractError::InvalidPermissionlessPairPolicy {
            max_total_fee: max_total_fee.to_string(),
            min_protocol_fee: min_protocol_fee.to_string(),
        });
    }

    PERMISSIONLESS_POLICY.save(
        deps.storage,
        &PermissionlessPairPolicy {
            max_total_fee,
            min_protocol_fee,
        },
    )?;

    Ok(Response::new().add_attributes(vec![
        ("action", "update_permissionless_pair_policy".to_string()),
        ("max_total_fee", max_total_fee.to_string()),
        ("min_protocol_fee", min_protocol_fee.to_string()),
    ]))
}

/// Validates StableSwap parameters before instantiating the pair (the pair re-checks these).
/// StableSwap LP minting uses raw amounts while swaps are decimal-normalized, so assets with
/// different decimals are rejected (audit A-2). Note: there is still no imbalance fee on
/// StableSwap deposits, even for same-decimal pairs.
fn validate_stableswap_params(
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

/// Creates a Pair
pub fn create_pair(
    deps: DepsMut,
    env: Env,
    info: MessageInfo,
    asset_infos: [AssetInfo; 2],
    pool_fees: PoolFee,
    pair_type: PairType,
    token_factory_lp: bool,
) -> Result<Response, ContractError> {
    let config: Config = CONFIG.load(deps.storage)?;

    // Spam protection: caller must attach at least pair_creation_fee.
    let fee = &config.pair_creation_fee;
    let sent = info
        .funds
        .iter()
        .find(|c| c.denom == fee.denom)
        .map(|c| c.amount)
        .unwrap_or(Uint128::zero());
    if sent < fee.amount {
        return Err(ContractError::InsufficientPairCreationFee {
            expected: fee.amount.to_string(),
            denom: fee.denom.clone(),
            got: sent.to_string(),
        });
    }

    if asset_infos[0] == asset_infos[1] {
        return Err(ContractError::SameAsset {});
    }

    let asset_1_decimal =
        match asset_infos[0].query_decimals(env.contract.address.clone(), &deps.querier) {
            Ok(decimal) => decimal,
            Err(_) => {
                return Err(ContractError::InvalidAsset {
                    asset: asset_infos[0].to_string(),
                });
            }
        };

    let asset_2_decimal =
        match asset_infos[1].query_decimals(env.contract.address.clone(), &deps.querier) {
            Ok(decimal) => decimal,
            Err(_) => {
                return Err(ContractError::InvalidAsset {
                    asset: asset_infos[1].to_string(),
                });
            }
        };

    let raw_infos = [
        asset_infos[0].to_raw(deps.api)?,
        asset_infos[1].to_raw(deps.api)?,
    ];

    let asset_decimals = [asset_1_decimal, asset_2_decimal];

    validate_stableswap_params(&pair_type, asset_decimals)?;

    let pair_key = pair_key(&raw_infos);
    if let Ok(Some(_)) = PAIRS.may_load(deps.storage, &pair_key) {
        return Err(ContractError::ExistingPair {});
    }

    TMP_PAIR_INFO.save(
        deps.storage,
        &TmpPairInfo {
            pair_key,
            asset_infos: raw_infos,
            asset_decimals,
            pair_type: pair_type.clone(),
        },
    )?;

    // prepare labels for creating the pair token with a meaningful name
    let asset0_label = asset_infos[0].clone().get_label(&deps.as_ref())?;
    let asset1_label = asset_infos[1].clone().get_label(&deps.as_ref())?;
    let pair_label = format!("{asset0_label}-{asset1_label} pair");

    // Forward the pair creation fee to the fee collector (skip when zero —
    // BankMsg::Send rejects empty/zero coin amounts).
    let creation_fee_msg: Option<CosmosMsg> = if fee.amount.is_zero() {
        None
    } else {
        Some(CosmosMsg::Bank(BankMsg::Send {
            to_address: config.fee_collector_addr.to_string(),
            amount: vec![coin(fee.amount.u128(), fee.denom.clone())],
        }))
    };

    // Strip the creation fee from the funds forwarded into the pair instantiate,
    // so the pair contract only receives any additional funds the caller attached.
    let instantiate_funds: Vec<cosmwasm_std::Coin> = info
        .funds
        .into_iter()
        .filter_map(|mut c| {
            if c.denom == fee.denom {
                c.amount = c.amount.saturating_sub(fee.amount);
                if c.amount.is_zero() {
                    None
                } else {
                    Some(c)
                }
            } else {
                Some(c)
            }
        })
        .collect();

    let mut response = Response::new();
    if let Some(fee_msg) = creation_fee_msg {
        response = response.add_message(fee_msg);
    }
    Ok(response
        .add_attributes(vec![
            ("action", "create_pair"),
            ("pair", &format!("{asset0_label}-{asset1_label}")),
            ("pair_label", pair_label.as_str()),
            ("pair_type", pair_type.get_label()),
        ])
        .add_submessage(SubMsg {
            id: CREATE_PAIR_RESPONSE,
            gas_limit: None,
            msg: CosmosMsg::Wasm(WasmMsg::Instantiate {
                code_id: config.pair_code_id,
                funds: instantiate_funds,
                admin: Some(env.contract.address.to_string()),
                label: pair_label,
                msg: to_json_binary(&PairInstantiateMsg {
                    asset_infos,
                    token_code_id: config.token_code_id,
                    asset_decimals,
                    pool_fees,
                    fee_collector_addr: config.fee_collector_addr.to_string(),
                    pair_type: pair_type.clone(),
                    token_factory_lp,
                })?,
            }),
            reply_on: ReplyOn::Success,
        }))
}

#[allow(clippy::too_many_arguments)]
/// Updates a trio config
pub fn update_trio_config(
    deps: DepsMut,
    trio_addr: String,
    owner: Option<String>,
    fee_collector_addr: Option<String>,
    pool_fees: Option<TrioPoolFee>,
    feature_toggle: Option<TrioFeatureToggle>,
    amp_factor: Option<RampAmp>,
) -> Result<Response, ContractError> {
    Ok(Response::new()
        .add_message(wasm_execute(
            deps.api.addr_validate(&trio_addr)?.to_string(),
            &pool_network::trio::ExecuteMsg::UpdateConfig {
                owner,
                fee_collector_addr,
                pool_fees,
                feature_toggle,
                amp_factor,
            },
            vec![],
        )?)
        .add_attribute("action", "update_trio_config"))
}

/// Creates a Trio
pub fn create_trio(
    deps: DepsMut,
    env: Env,
    info: MessageInfo,
    asset_infos: [AssetInfo; 3],
    pool_fees: TrioPoolFee,
    amp_factor: u64,
    token_factory_lp: bool,
) -> Result<Response, ContractError> {
    let config: Config = CONFIG.load(deps.storage)?;

    if (asset_infos[0] == asset_infos[1])
        || (asset_infos[0] == asset_infos[2])
        || (asset_infos[1] == asset_infos[2])
    {
        return Err(ContractError::SameAsset {});
    }

    let asset_1_decimal =
        match asset_infos[0].query_decimals(env.contract.address.clone(), &deps.querier) {
            Ok(decimal) => decimal,
            Err(_) => {
                return Err(ContractError::InvalidAsset {
                    asset: asset_infos[0].to_string(),
                });
            }
        };

    let asset_2_decimal =
        match asset_infos[1].query_decimals(env.contract.address.clone(), &deps.querier) {
            Ok(decimal) => decimal,
            Err(_) => {
                return Err(ContractError::InvalidAsset {
                    asset: asset_infos[1].to_string(),
                });
            }
        };
    let asset_3_decimal =
        match asset_infos[2].query_decimals(env.contract.address.clone(), &deps.querier) {
            Ok(decimal) => decimal,
            Err(_) => {
                return Err(ContractError::InvalidAsset {
                    asset: asset_infos[2].to_string(),
                });
            }
        };

    let raw_infos = [
        asset_infos[0].to_raw(deps.api)?,
        asset_infos[1].to_raw(deps.api)?,
        asset_infos[2].to_raw(deps.api)?,
    ];

    let asset_decimals = [asset_1_decimal, asset_2_decimal, asset_3_decimal];

    let trio_key = trio_key(&raw_infos);
    if let Ok(Some(_)) = TRIOS.may_load(deps.storage, &trio_key) {
        return Err(ContractError::ExistingTrio {});
    }

    TMP_TRIO_INFO.save(
        deps.storage,
        &TmpTrioInfo {
            trio_key,
            asset_infos: raw_infos,
            asset_decimals,
        },
    )?;

    // prepare labels for creating the pair token with a meaningful name
    let asset0_label = asset_infos[0].clone().get_label(&deps.as_ref())?;
    let asset1_label = asset_infos[1].clone().get_label(&deps.as_ref())?;
    let asset2_label = asset_infos[2].clone().get_label(&deps.as_ref())?;
    let trio_label = format!("{asset0_label}-{asset1_label}-{asset2_label} trio");

    Ok(Response::new()
        .add_attributes(vec![
            ("action", "create_trio"),
            (
                "trio",
                &format!("{asset0_label}-{asset1_label}-{asset2_label}"),
            ),
            ("trio_label", trio_label.as_str()),
        ])
        .add_submessage(SubMsg {
            id: CREATE_TRIO_RESPONSE,
            gas_limit: None,
            msg: CosmosMsg::Wasm(WasmMsg::Instantiate {
                code_id: config.trio_code_id,
                funds: info.funds,
                admin: Some(env.contract.address.to_string()),
                label: trio_label,
                msg: to_json_binary(&TrioInstantiateMsg {
                    asset_infos,
                    token_code_id: config.token_code_id,
                    asset_decimals,
                    pool_fees,
                    fee_collector_addr: config.fee_collector_addr.to_string(),
                    amp_factor,
                    token_factory_lp,
                })?,
            }),
            reply_on: ReplyOn::Success,
        }))
}

pub fn remove_pair(
    deps: DepsMut,
    _env: Env,
    asset_infos: [AssetInfo; 2],
) -> Result<Response, ContractError> {
    let raw_infos = [
        asset_infos[0].to_raw(deps.api)?,
        asset_infos[1].to_raw(deps.api)?,
    ];

    let pair_key = pair_key(&raw_infos);
    let pair = PAIRS.may_load(deps.storage, &pair_key)?;

    let Some(pair) = pair else {
        return Err(ContractError::UnExistingPair {});
    };

    PAIRS.remove(deps.storage, &pair_key);

    Ok(Response::new().add_attributes(vec![
        ("action", "remove_pair"),
        (
            "pair_contract_addr",
            deps.api.addr_humanize(&pair.contract_addr)?.as_ref(),
        ),
    ]))
}

pub fn remove_trio(
    deps: DepsMut,
    _env: Env,
    asset_infos: [AssetInfo; 3],
) -> Result<Response, ContractError> {
    let raw_infos = [
        asset_infos[0].to_raw(deps.api)?,
        asset_infos[1].to_raw(deps.api)?,
        asset_infos[2].to_raw(deps.api)?,
    ];

    let trio_key = trio_key(&raw_infos);
    let trio = TRIOS.may_load(deps.storage, &trio_key)?;

    let Some(trio) = trio else {
        return Err(ContractError::NonExistantTrio {});
    };

    TRIOS.remove(deps.storage, &trio_key);

    Ok(Response::new().add_attributes(vec![
        ("action", "remove_trio"),
        (
            "trio_contract_addr",
            deps.api.addr_humanize(&trio.contract_addr)?.as_ref(),
        ),
    ]))
}

/// Highest number of decimals a non-owner may register for a denom.
pub const MAX_PERMISSIONLESS_DECIMALS: u8 = 18;

/// Restrictions applied to `AddNativeTokenDecimals` when the sender is not the factory owner:
/// the denom must not be registered yet, the decimals must be plausible, and the sender must
/// attach a unit of the denom, which proves that it exists on chain. Only the owner can change
/// the decimals of a registered denom.
pub fn validate_permissionless_denom(
    storage: &dyn Storage,
    info: &MessageInfo,
    denom: &str,
    decimals: u8,
) -> Result<(), ContractError> {
    if ALLOW_NATIVE_TOKENS.has(storage, denom.as_bytes()) {
        return Err(ContractError::DenomAlreadyRegistered {
            denom: denom.to_string(),
        });
    }
    if decimals > MAX_PERMISSIONLESS_DECIMALS {
        return Err(ContractError::InvalidDecimals {
            decimals,
            max: MAX_PERMISSIONLESS_DECIMALS,
        });
    }
    match info.funds.as_slice() {
        [coin] if coin.denom == denom && !coin.amount.is_zero() => Ok(()),
        _ => Err(ContractError::InvalidVerificationBalance {}),
    }
}

/// Adds native/ibc token with decimals to the factory's whitelist so it can create pairs with that asset
pub fn add_native_token_decimals(
    deps: DepsMut,
    denom: String,
    decimals: u8,
) -> Result<Response, ContractError> {
    add_allow_native_token(deps.storage, denom.to_string(), decimals)?;

    Ok(Response::new().add_attributes(vec![
        ("action", "add_allow_native_token"),
        ("denom", &denom),
        ("decimals", &decimals.to_string()),
    ]))
}

/// Migrates a pair.
pub fn execute_migrate_pair(
    deps: DepsMut,
    contract: String,
    code_id: Option<u64>,
) -> Result<Response, ContractError> {
    let config: Config = CONFIG.load(deps.storage)?;
    let pair_code_id = code_id.unwrap_or(config.pair_code_id);

    let pool_response: pair::PoolResponse = deps
        .querier
        .query_wasm_smart(contract.as_str(), &pair::QueryMsg::Pool {})?;

    if pool_response.assets.len() != 2 {
        return Err(ContractError::MigratingWrongPool {});
    }

    Ok(
        Response::new().add_message(CosmosMsg::Wasm(WasmMsg::Migrate {
            contract_addr: contract,
            new_code_id: pair_code_id,
            msg: to_json_binary(&PairMigrateMsg {})?,
        })),
    )
}

/// Migrates a trio.
pub fn execute_migrate_trio(
    deps: DepsMut,
    contract: String,
    code_id: Option<u64>,
) -> Result<Response, ContractError> {
    let config: Config = CONFIG.load(deps.storage)?;
    let trio_code_id = code_id.unwrap_or(config.trio_code_id);

    let trio_response: trio::PoolResponse = deps
        .querier
        .query_wasm_smart(contract.as_str(), &trio::QueryMsg::Pool {})?;

    if trio_response.assets.len() != 3 {
        return Err(ContractError::MigratingWrongPool {});
    }

    Ok(
        Response::new().add_message(CosmosMsg::Wasm(WasmMsg::Migrate {
            contract_addr: contract,
            new_code_id: trio_code_id,
            msg: to_json_binary(&TrioMigrateMsg {})?,
        })),
    )
}
