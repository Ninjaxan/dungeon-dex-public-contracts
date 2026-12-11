#[cfg(not(feature = "library"))]
use cosmwasm_std::entry_point;
use cosmwasm_std::{
    coin, to_json_binary, Addr, BalanceResponse, BankMsg, BankQuery, Binary, CosmosMsg, Decimal,
    Deps, DepsMut, Env, MessageInfo, QueryRequest, Reply, Response, StdResult, Uint128,
};
use cw2::{get_contract_version, set_contract_version};
use semver::Version;

use white_whale_std::fee_collector::{
    Config, ExecuteMsg, ForwardFeesResponse, InstantiateMsg, MigrateMsg, QueryMsg,
};
use white_whale_std::pool_network::asset::{Asset, AssetInfo, ToCoins};

use crate::error::ContractError;
use crate::queries::query_distribution_asset;
use crate::state::{CONFIG, TAKE_RATE_HISTORY, TMP_EPOCH};
use crate::ContractError::MigrateInvalidVersion;
use crate::{commands, migrations, queries};

const CONTRACT_NAME: &str = "white_whale-fee_collector";
const CONTRACT_VERSION: &str = env!("CARGO_PKG_VERSION");
pub(crate) const FEES_COLLECTION_REPLY_ID: u64 = 1u64;
pub(crate) const FEES_AGGREGATION_REPLY_ID: u64 = 2u64;
/// A fee swap that fails (e.g. over the spread limit) is skipped; the asset waits for the next run.
pub(crate) const AGGREGATION_SWAP_REPLY_ID: u64 = 3u64;

#[entry_point]
pub fn instantiate(
    deps: DepsMut,
    _env: Env,
    info: MessageInfo,
    _msg: InstantiateMsg,
) -> Result<Response, ContractError> {
    set_contract_version(deps.storage, CONTRACT_NAME, CONTRACT_VERSION)?;

    let config = Config {
        owner: deps.api.addr_validate(info.sender.as_str())?,
        pool_router: Addr::unchecked(""),
        fee_distributor: Addr::unchecked(""),
        pool_factory: Addr::unchecked(""),
        vault_factory: Addr::unchecked(""),
        take_rate: Decimal::zero(),
        take_rate_dao_address: Addr::unchecked(""),
        is_take_rate_active: false,
    };

    CONFIG.save(deps.storage, &config)?;

    Ok(Response::new()
        .add_attribute("action", "instantiate")
        .add_attribute("owner", config.owner.as_str()))
}

#[entry_point]
pub fn reply(deps: DepsMut, env: Env, msg: Reply) -> Result<Response, ContractError> {
    if msg.id == AGGREGATION_SWAP_REPLY_ID {
        return Ok(Response::default().add_attribute("action", "aggregation_swap_skipped"));
    }

    if msg.id == FEES_AGGREGATION_REPLY_ID {
        let mut epoch = TMP_EPOCH
            .may_load(deps.storage)?
            .ok_or(ContractError::CannotReadEpoch {})?;

        let asset_info = query_distribution_asset(deps.as_ref())?;

        let mut token_balance: Uint128 = match asset_info.clone() {
            AssetInfo::Token { .. } => {
                return Err(ContractError::InvalidContractsFeeAggregation {})
            }
            AssetInfo::NativeToken { denom } => {
                let balance_response: BalanceResponse =
                    deps.querier.query(&QueryRequest::Bank(BankQuery::Balance {
                        address: env.contract.address.to_string(),
                        denom,
                    }))?;
                balance_response.amount.amount
            }
        };

        let mut messages = vec![];

        let config: Config = CONFIG.load(deps.storage)?;
        // check if the take rate is active
        if config.is_take_rate_active
            && config.take_rate != Decimal::zero()
            && !config.take_rate_dao_address.to_string().is_empty()
        {
            // take rate fee from token_balance and send it to dao
            // in case there's an error in the calculation, default to zero so the operation doesn't fail
            let take_rate_fee = token_balance
                .checked_mul_floor(config.take_rate)
                .unwrap_or(Uint128::zero());
            token_balance = token_balance.saturating_sub(take_rate_fee);

            if !take_rate_fee.is_zero() {
                messages.push(CosmosMsg::Bank(BankMsg::Send {
                    to_address: config.take_rate_dao_address.to_string(),
                    amount: vec![Asset {
                        info: asset_info.clone(),
                        amount: take_rate_fee,
                    }]
                    .to_coins()?,
                }));

                TAKE_RATE_HISTORY.save(
                    deps.storage,
                    epoch.id.u64(),
                    &coin(take_rate_fee.u128(), asset_info.to_string()),
                )?;
            }
        }

        // if not zero, it means there were fees aggregated
        if !token_balance.is_zero() {
            let fees = vec![Asset {
                info: asset_info,
                amount: token_balance,
            }];

            epoch.total = fees.clone();
            epoch.available = fees.clone();

            // send tokens to fee distributor
            let config = CONFIG.load(deps.storage)?;
            messages.push(CosmosMsg::Bank(BankMsg::Send {
                to_address: config.fee_distributor.to_string(),
                amount: fees.to_coins()?,
            }));
        }

        TMP_EPOCH.remove(deps.storage);

        Ok(Response::default()
            .add_attribute("action", "reply")
            .add_attribute("new_epoch", epoch.to_string())
            .add_messages(messages)
            .set_data(to_json_binary(&ForwardFeesResponse { epoch })?))
    } else {
        Err(ContractError::UnknownReplyId(msg.id))
    }
}

#[entry_point]
pub fn execute(
    deps: DepsMut,
    env: Env,
    info: MessageInfo,
    msg: ExecuteMsg,
) -> Result<Response, ContractError> {
    match msg {
        ExecuteMsg::CollectFees { collect_fees_for } => {
            commands::collect_fees(deps, collect_fees_for)
        }
        ExecuteMsg::UpdateConfig {
            owner,
            pool_router,
            fee_distributor,
            pool_factory,
            vault_factory,
            take_rate,
            take_rate_dao_address,
            is_take_rate_active,
        } => commands::update_config(
            deps,
            info,
            owner,
            pool_router,
            fee_distributor,
            pool_factory,
            vault_factory,
            take_rate,
            take_rate_dao_address,
            is_take_rate_active,
        ),
        ExecuteMsg::AggregateFees { aggregate_fees_for } => {
            commands::aggregate_fees(deps, info, env, aggregate_fees_for)
        }
        ExecuteMsg::ForwardFees { epoch, .. } => commands::forward_fees(deps, info, env, epoch),
        ExecuteMsg::DrainToOwner {} => drain_to_owner(deps, env, info),
    }
}

/// Owner-only sweep. Sends every native balance held by the contract to the
/// owner address. Used to collect protocol fees to the owner
/// without going through the fee_distributor.
fn drain_to_owner(deps: DepsMut, env: Env, info: MessageInfo) -> Result<Response, ContractError> {
    let config = CONFIG.load(deps.storage)?;
    if info.sender != config.owner {
        return Err(ContractError::Unauthorized {});
    }
    let balances = deps.querier.query_all_balances(&env.contract.address)?;
    let mut messages: Vec<CosmosMsg> = vec![];
    for coin in balances.into_iter() {
        if !coin.amount.is_zero() {
            messages.push(CosmosMsg::Bank(BankMsg::Send {
                to_address: config.owner.to_string(),
                amount: vec![coin],
            }));
        }
    }
    Ok(Response::new()
        .add_messages(messages)
        .add_attribute("action", "drain_to_owner")
        .add_attribute("to", config.owner.to_string()))
}

#[entry_point]
pub fn query(deps: Deps, _env: Env, msg: QueryMsg) -> StdResult<Binary> {
    match msg {
        QueryMsg::Config {} => to_json_binary(&queries::query_config(deps)?),
        QueryMsg::Fees {
            query_fees_for,
            all_time,
        } => to_json_binary(&queries::query_fees(
            deps,
            query_fees_for,
            all_time.unwrap_or(false),
        )?),
        QueryMsg::TakeRateHistory { epoch_id } => {
            to_json_binary(&queries::query_take_rate_history(deps, epoch_id)?)
        }
    }
}

#[cfg(not(tarpaulin_include))]
#[entry_point]
pub fn migrate(mut deps: DepsMut, env: Env, _msg: MigrateMsg) -> Result<Response, ContractError> {
    use white_whale_std::migrate_guards::check_contract_name;

    let version: Version = CONTRACT_VERSION.parse()?;
    let storage_version: Version = get_contract_version(deps.storage)?.version.parse()?;

    if storage_version >= version {
        return Err(MigrateInvalidVersion {
            current_version: storage_version,
            new_version: version,
        });
    }

    check_contract_name(deps.storage, CONTRACT_NAME.to_string())?;

    if storage_version < Version::parse("1.2.0")? {
        migrations::migrate_to_v120(deps.branch())?;
    }

    // Set the owner to the Dungeon admin address used at the time of this migration
    let admin = deps.api.addr_validate("dungeon13x4pynlp86prhcmtns742kgsgu7pjtzj72eycc")?;
    let mut config = CONFIG.load(deps.storage)?;
    config.owner = admin.clone();
    config.take_rate_dao_address = admin.clone();
    config.is_take_rate_active = true;
    CONFIG.save(deps.storage, &config)?;

    // Send every native token balance held by this contract to that owner.
    // The fee_collector has been accumulating fees with no distribution path
    // (zero DGN bonders), so we flush the backlog atomically on migrate.
    let all_balances = deps.querier.query_all_balances(&env.contract.address)?;
    let mut drain_msgs: Vec<CosmosMsg> = vec![];
    for coin in all_balances.iter() {
        if !coin.amount.is_zero() {
            drain_msgs.push(CosmosMsg::Bank(BankMsg::Send {
                to_address: admin.to_string(),
                amount: vec![coin.clone()],
            }));
        }
    }

    set_contract_version(deps.storage, CONTRACT_NAME, CONTRACT_VERSION)?;
    Ok(Response::default()
        .add_messages(drain_msgs)
        .add_attribute("action", "migrate_v140")
        .add_attribute("new_owner", admin.to_string()))
}
