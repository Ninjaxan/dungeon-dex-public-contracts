use cosmwasm_std::{coin, Binary, ContractResult, Empty, Response, SystemResult};
use cosmwasm_vm::testing::{mock_env, mock_info, MockApi, MockStorage};
use cosmwasm_vm::{call_execute, call_instantiate, call_query, Backend, BackendResult, GasInfo, Instance, InstanceOptions, Querier, Size};
use serde_json::{json, Value};
use std::{cell::RefCell, collections::HashMap, rc::Rc};

#[derive(Clone)]
struct Q(Rc<RefCell<HashMap<String, Value>>>);
unsafe impl Send for Q {}
unsafe impl Sync for Q {}
impl Querier for Q {
    fn query_raw(&self, r: &[u8], _: u64) -> BackendResult<SystemResult<ContractResult<Binary>>> {
        let r: Value = serde_json::from_slice(r).unwrap();
        let s = self.0.borrow();
        let out = if let Some(b) = r.pointer("/bank/balance") {
            json!({"amount":{"denom":b["denom"],"amount":s.get(b["denom"].as_str().unwrap()).cloned().unwrap_or(json!("0"))}})
        } else if let Some(b) = r.pointer("/bank/supply") {
            json!({"amount":{"denom":b["denom"],"amount":s.get("supply").cloned().unwrap_or(json!("0"))}})
        } else if let Some(w) = r.pointer("/wasm/smart") {
            let msg = Binary::from_base64(w["msg"].as_str().unwrap()).unwrap();
            let msg: Value = serde_json::from_slice(&msg).unwrap();
            let key = format!("{}|{}", w["contract_addr"].as_str().unwrap(), msg.as_object().unwrap().keys().next().unwrap());
            s.get(&key).cloned().unwrap_or_else(|| panic!("unexpected query {key}"))
        } else { panic!("unexpected query {r}") };
        (Ok(SystemResult::Ok(ContractResult::Ok(Binary(serde_json::to_vec(&out).unwrap())))), GasInfo::free())
    }
}
fn main() {
    let wasm = std::fs::read(std::env::args().nth(1).unwrap()).unwrap();
    for (name, token, hub, rate) in [
        ("ampLUNA", "terra1ecgazyd0waaj3g7l9cmy5gulhxkps2gmxu9ghducvuypjq68mq2s5lvsct", "terra10788fkzah89xrdm27zkj5yvhj9x3494lxawzm5qq3vvxcqz2yzaqyd3enk", "2.528544441959481086"),
        ("boneLUNA", "terra17aj4ty4sz4yhgm08na8drc0v03v2jwr3waxcqrwhajj729zhl7zqnpc0ml", "terra1l2nd99yze5fszmhl5svyh5fky9wm4nz4etlgnztfu4e8809gd52q04n3ea", "1.769853481779779292"),
    ] {
        let q = Q(Rc::new(RefCell::new(HashMap::new())));
        let set = |k: String, v: Value| { q.0.borrow_mut().insert(k, v); };
        set(format!("{token}|token_info"), json!({"name":name,"symbol":name,"decimals":6,"total_supply":"1"}));
        set(format!("{token}|balance"), json!({"balance":"0"}));
        set(format!("{hub}|state"), json!({"total_ustake":"1","exchange_rate":rate,"unlocked_coins":[],"unbonding":"0"}));
        let mut vm = Instance::from_code(&wasm, Backend { api: MockApi::default(), storage: MockStorage::new(), querier: q.clone() },
            InstanceOptions { gas_limit: 500_000_000_000_000, print_debug: false }, Some(Size::mebi(64))).unwrap();
        let env = mock_env();
        let luna = json!({"native_token":{"denom":"uluna"}}); let lst = json!({"token":{"contract_addr":token}});
        let b = |v: Value| serde_json::to_vec(&v).unwrap();
        let r: Response<Empty> = call_instantiate(&mut vm, &env, &mock_info("factory", &[]), &b(json!({
            "asset_infos":[luna,lst],"token_code_id":2823,"asset_decimals":[6,6],"fee_collector_addr":"lee",
            "pool_fees":{"protocol_fee":{"share":"0.0002"},"swap_fee":{"share":"0.0008"},"burn_fee":{"share":"0"}},
            "pair_type":{"stable_swap":{"amp":100}},"token_factory_lp":true}))).unwrap().unwrap();
        println!("== {name} init msg {}", serde_json::to_string(&r.messages[0].msg).unwrap().chars().take(90).collect::<String>());
        let f: f64 = rate.parse().unwrap();
        let t = 400_000_000u128; let l = (t as f64 * f) as u128;
        set("uluna".into(), json!(l.to_string()));
        let r: Response<Empty> = call_execute(&mut vm, &env, &mock_info("lee", &[coin(l, "uluna")]), &b(json!({"provide_liquidity":{"assets":[{"info":luna,"amount":l.to_string()},{"info":lst,"amount":t.to_string()}]}}))).unwrap().unwrap();
        println!("deposit {l} LUNA + {t} -> share {}", r.attributes.iter().find(|a| a.key == "share").unwrap().value);
        // Uneven pool for the swaps.
        let (pl, pt) = (l * 13 / 10, t); set("uluna".into(), json!(pl.to_string())); set(format!("{token}|balance"), json!({"balance":pt.to_string()}));
        for (offer, amt) in [("lst", 20_000_000u128), ("luna", 50_000_000u128)] {
            let info = if offer == "lst" { &lst } else { &luna };
            let sim: Value = serde_json::from_slice(&call_query(&mut vm, &env, &b(json!({"simulation":{"offer_asset":{"info":info,"amount":amt.to_string()}}}))).unwrap().unwrap()).unwrap();
            println!("SIM {name} {offer} {amt} {rate} {pl} {pt} {}", sim["return_amount"].as_str().unwrap());
        }
        // Execute the cw20 sale; the pool already holds the incoming tokens, as on chain.
        set(format!("{token}|balance"), json!({"balance":(pt + 20_000_000).to_string()}));
        let hook = Binary(b(json!({"swap":{"max_spread":"0.02"}})));
        let r: Response<Empty> = call_execute(&mut vm, &env, &mock_info(token, &[]), &b(json!({"receive":{"sender":"lee","amount":"20000000","msg":hook}}))).unwrap().unwrap();
        println!("executed sale paid {}", serde_json::to_string(&r.messages[0].msg).unwrap());
    }
}
