//! dgn-burner — burns every native coin sent with `{"burn":{}}`.
//!
//! No owner, no admin, no withdraw: the contract can never hold or return
//! funds, it only destroys them (BankMsg::Burn; the wasm module account has
//! the Burner permission on dungeon-1), so chain total supply drops. It keeps a
//! running total per denom so anyone can query how much has been burned.
//! Used to burn protocol fees.

use cosmwasm_std::{
    entry_point, to_json_binary, BankMsg, Binary, Coin, Deps, DepsMut, Env, MessageInfo, Response,
    StdError, StdResult, Uint128,
};
use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct InstantiateMsg {}

#[derive(Serialize, Deserialize, Debug, Clone)]
#[serde(rename_all = "snake_case")]
pub enum ExecuteMsg {
    /// Burn every coin attached to this message.
    Burn {},
}

#[derive(Serialize, Deserialize, Debug, Clone)]
#[serde(rename_all = "snake_case")]
pub enum QueryMsg {
    /// Total ever burned through this contract for `denom` (Uint128 string).
    TotalBurned { denom: String },
}

fn total_key(denom: &str) -> Vec<u8> {
    [b"burned:".as_slice(), denom.as_bytes()].concat()
}

fn total_burned(deps: Deps, denom: &str) -> StdResult<Uint128> {
    match deps.storage.get(&total_key(denom)) {
        None => Ok(Uint128::zero()),
        Some(raw) => {
            let s = String::from_utf8(raw).map_err(|_| StdError::generic_err("corrupt total"))?;
            Ok(Uint128::new(s.parse::<u128>().map_err(|_| StdError::generic_err("corrupt total"))?))
        }
    }
}

#[entry_point]
pub fn instantiate(_deps: DepsMut, _env: Env, _info: MessageInfo, _msg: InstantiateMsg) -> StdResult<Response> {
    Ok(Response::new().add_attribute("action", "instantiate"))
}

#[entry_point]
pub fn execute(deps: DepsMut, _env: Env, info: MessageInfo, msg: ExecuteMsg) -> StdResult<Response> {
    match msg {
        ExecuteMsg::Burn {} => {
            let coins: Vec<Coin> = info.funds.into_iter().filter(|c| !c.amount.is_zero()).collect();
            if coins.is_empty() {
                return Err(StdError::generic_err("attach the coins to burn"));
            }
            for c in &coins {
                let total = total_burned(deps.as_ref(), &c.denom)?.checked_add(c.amount)?;
                deps.storage.set(&total_key(&c.denom), total.to_string().as_bytes());
            }
            let burned = coins.iter().map(|c| c.to_string()).collect::<Vec<_>>().join(",");
            Ok(Response::new()
                .add_message(BankMsg::Burn { amount: coins })
                .add_attribute("action", "burn")
                .add_attribute("sender", info.sender)
                .add_attribute("burned", burned))
        }
    }
}

#[entry_point]
pub fn query(deps: Deps, _env: Env, msg: QueryMsg) -> StdResult<Binary> {
    match msg {
        QueryMsg::TotalBurned { denom } => to_json_binary(&total_burned(deps, &denom)?),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cosmwasm_std::{coins, Addr, Empty};
    use cw_multi_test::{App, Contract, ContractWrapper, Executor};

    fn burner() -> Box<dyn Contract<Empty>> {
        Box::new(ContractWrapper::new(execute, instantiate, query))
    }

    #[test]
    fn burns_supply_and_counts_it() {
        let owner = Addr::unchecked("treasury");
        let mut app = App::new(|router, _, storage| {
            router.bank.init_balance(storage, &owner, coins(1_000_000_000, "udgn")).unwrap();
        });
        let code = app.store_code(burner());
        let addr = app
            .instantiate_contract(code, owner.clone(), &InstantiateMsg {}, &[], "dgn-burner", None)
            .unwrap();

        app.execute_contract(owner.clone(), addr.clone(), &ExecuteMsg::Burn {}, &coins(250_000_000, "udgn")).unwrap();
        app.execute_contract(owner.clone(), addr.clone(), &ExecuteMsg::Burn {}, &coins(50_000_000, "udgn")).unwrap();

        // Supply really dropped: nothing sits in the contract, the sender is down 300 DGN.
        assert_eq!(app.wrap().query_balance(&addr, "udgn").unwrap().amount.u128(), 0);
        assert_eq!(app.wrap().query_balance(&owner, "udgn").unwrap().amount.u128(), 700_000_000);
        assert_eq!(app.wrap().query_supply("udgn").unwrap().amount.u128(), 700_000_000);
        let total: Uint128 = app
            .wrap()
            .query_wasm_smart(&addr, &QueryMsg::TotalBurned { denom: "udgn".into() })
            .unwrap();
        assert_eq!(total.u128(), 300_000_000);

        // Nothing attached = refused.
        assert!(app.execute_contract(owner, addr, &ExecuteMsg::Burn {}, &[]).is_err());
    }
}
