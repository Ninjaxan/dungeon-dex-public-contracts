use cosmwasm_std::{
    to_json_binary, Addr, Coin, CosmosMsg, Decimal, Deps, DepsMut, Env, MessageInfo, Response,
    WasmMsg,
};

use crate::state::{Config, HopOffer, CONFIG, PENDING_HOP};

use crate::error::ContractError;
use cw20::Cw20ExecuteMsg;
use white_whale_std::pool_network;
use white_whale_std::pool_network::asset::{Asset, AssetInfo, PairInfo};
use white_whale_std::pool_network::pair::ExecuteMsg as PairExecuteMsg;
use white_whale_std::pool_network::querier::query_pair_info;
use white_whale_std::pool_network::router::SwapOperation;

/// Execute swap operation
/// swap the amount received for this hop (the user's funds, or the previous hop's output)
pub fn execute_swap_operation(
    deps: DepsMut,
    env: Env,
    info: MessageInfo,
    operation: SwapOperation,
    to: Option<String>,
    max_spread: Option<Decimal>,
) -> Result<Response, ContractError> {
    if env.contract.address != info.sender {
        return Err(ContractError::Unauthorized {});
    }

    let messages: Vec<CosmosMsg> = match operation {
        SwapOperation::TerraSwap {
            offer_asset_info,
            ask_asset_info,
        } => {
            let config: Config = CONFIG.load(deps.as_ref().storage)?;
            let terraswap_factory = deps.api.addr_humanize(&config.terraswap_factory)?;
            let pair_info: PairInfo = query_pair_info(
                &deps.querier,
                terraswap_factory,
                &[offer_asset_info.clone(), ask_asset_info.clone()],
            )?;

            // never spend the router's whole balance: only what this swap brought in
            let amount = match PENDING_HOP
                .may_load(deps.storage)?
                .ok_or(ContractError::Unauthorized {})?
            {
                HopOffer::Exact(amount) => amount,
                HopOffer::Baseline(baseline) => offer_asset_info
                    .query_pool(&deps.querier, deps.api, env.contract.address.clone())?
                    .checked_sub(baseline)?,
            };

            if to.is_some() {
                // last hop: the output goes to the receiver
                PENDING_HOP.remove(deps.storage);
            } else {
                // the next hop spends only what this swap adds to the router's balance
                let baseline =
                    ask_asset_info.query_pool(&deps.querier, deps.api, env.contract.address)?;
                PENDING_HOP.save(deps.storage, &HopOffer::Baseline(baseline))?;
            }
            let offer_asset: Asset = Asset {
                info: offer_asset_info,
                amount,
            };

            vec![asset_into_swap_msg(
                deps.as_ref(),
                Addr::unchecked(pair_info.contract_addr),
                offer_asset,
                max_spread,
                to,
            )?]
        }
    };

    Ok(Response::new().add_messages(messages))
}

pub fn asset_into_swap_msg(
    _deps: Deps,
    pair_contract: Addr,
    offer_asset: Asset,
    max_spread: Option<Decimal>,
    to: Option<String>,
) -> Result<CosmosMsg, ContractError> {
    match offer_asset.info.clone() {
        AssetInfo::NativeToken { denom } => Ok(CosmosMsg::Wasm(WasmMsg::Execute {
            contract_addr: pair_contract.to_string(),
            funds: vec![Coin {
                denom,
                amount: offer_asset.amount,
            }],
            msg: to_json_binary(&PairExecuteMsg::Swap {
                offer_asset,
                belief_price: None,
                max_spread,
                to,
            })?,
        })),
        AssetInfo::Token { contract_addr } => Ok(CosmosMsg::Wasm(WasmMsg::Execute {
            contract_addr,
            funds: vec![],
            msg: to_json_binary(&Cw20ExecuteMsg::Send {
                contract: pair_contract.to_string(),
                amount: offer_asset.amount,
                msg: to_json_binary(&pool_network::pair::Cw20HookMsg::Swap {
                    belief_price: None,
                    max_spread,
                    to,
                })?,
            })?,
        })),
    }
}
