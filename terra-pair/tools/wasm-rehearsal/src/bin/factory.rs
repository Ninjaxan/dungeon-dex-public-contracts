//! Upgrades the live Terra factory state to the new factory wasm and opens pools as a stranger.
//!   R=https://terra-rest.publicnode.com/cosmwasm/wasm/v1
//!   curl "$R/contract/terra1fdmuetmu6mn832y9vd95pfdp7shtc62fjcj9pwd9g0uall2h2f2q8nd4y5/state?pagination.limit=100" > state.json
//!   cargo run --release --bin factory -- dungeon_dex_factory.wasm state.json live_pair_3435.wasm
use bech32::{FromBase32, ToBase32, Variant};
use cosmwasm_std::{coin, Binary, Coin, ContractResult, Empty, Order, Response, SystemResult};
use cosmwasm_vm::testing::{mock_env, mock_info, MockStorage};
use cosmwasm_vm::*;
use serde_json::{json, Value};
use std::{cell::RefCell, collections::HashMap, rc::Rc};

const OWNER: &str = "terra1my03sqy7dr7rmjyzdwrh75ggte8ssh4nve3sqm";
const LIVE_PAIR: &str = "terra1ynnns4ud3h3zej73zw543h33v5zjtk92xu4vel3302menlf2rkmstrv0hl";
const ROAR: &str = "terra17aj4ty4sz4yhgm08na8drc0v03v2jwr3waxcqrwhajj729zhl7zqnpc0ml";

#[derive(Clone, Copy)]
struct TerraApi;
impl BackendApi for TerraApi {
    fn canonical_address(&self, human: &str) -> BackendResult<Vec<u8>> {
        let r = bech32::decode(human).ok().filter(|(p, _, _)| p == "terra").and_then(|(_, d, _)| Vec::from_base32(&d).ok());
        (r.ok_or(BackendError::user_err("bad address")), GasInfo::free())
    }
    fn human_address(&self, c: &[u8]) -> BackendResult<String> {
        (Ok(bech32::encode("terra", c.to_base32(), Variant::Bech32).unwrap()), GasInfo::free())
    }
}

#[derive(Clone, Default)]
struct Q(Rc<RefCell<HashMap<String, Value>>>);
unsafe impl Send for Q {}
unsafe impl Sync for Q {}
impl Querier for Q {
    fn query_raw(&self, r: &[u8], _: u64) -> BackendResult<SystemResult<ContractResult<Binary>>> {
        let r: Value = serde_json::from_slice(r).unwrap();
        let w = r.pointer("/wasm/smart").unwrap_or_else(|| panic!("unexpected query {r}"));
        let msg: Value = serde_json::from_slice(&Binary::from_base64(w["msg"].as_str().unwrap()).unwrap()).unwrap();
        let out = match self.0.borrow().get(&msg.to_string()) {
            Some(v) => ContractResult::Ok(Binary(b(v.clone()))),
            None => ContractResult::Err(format!("not found: {msg}")),
        };
        (Ok(SystemResult::Ok(out)), GasInfo::free())
    }
}
type Vm = Instance<TerraApi, MockStorage, Q>;
fn env() -> cosmwasm_std::Env {
    let mut e = mock_env();
    e.contract.address = cosmwasm_std::Addr::unchecked(LIVE_PAIR);
    e
}
fn b(v: Value) -> Vec<u8> { serde_json::to_vec(&v).unwrap() }
fn vm(path: &str, q: &Q) -> Vm {
    let backend = Backend { api: TerraApi, storage: MockStorage::new(), querier: q.clone() };
    let opts = InstanceOptions { gas_limit: 500_000_000_000_000, print_debug: false };
    Instance::from_code(&std::fs::read(path).unwrap(), backend, opts, Some(Size::mebi(64))).unwrap()
}
fn ask(f: &mut Vm, q: Value) -> Value {
    serde_json::from_slice(&call_query(f, &env(), &b(q)).unwrap().unwrap()).unwrap()
}
fn run(f: &mut Vm, who: &str, funds: &[Coin], m: Value) -> Result<Response<Empty>, String> {
    call_execute::<_, _, _, Empty>(f, &env(), &mock_info(who, funds), &b(m)).unwrap().into_result()
}
fn dump(f: &mut Vm) -> Vec<(Vec<u8>, Vec<u8>)> {
    f.with_storage(|s| {
        let id = s.scan(None, None, Order::Ascending).0.unwrap();
        Ok(s.all(id).0.unwrap())
    }).unwrap()
}

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let (wasm, state, pair_wasm) = (&a[1], &a[2], &a[3]);
    let q = Q::default();
    let mut f = vm(wasm, &q);
    let state: Value = serde_json::from_slice(&std::fs::read(state).unwrap()).unwrap();
    for m in state["models"].as_array().unwrap() {
        let k = m["key"].as_str().unwrap();
        let k: Vec<u8> = (0..k.len()).step_by(2).map(|i| u8::from_str_radix(&k[i..i + 2], 16).unwrap()).collect();
        let v = Binary::from_base64(m["value"].as_str().unwrap()).unwrap();
        f.with_storage(|s| { s.set(&k, &v).0.unwrap(); Ok(()) }).unwrap();
    }
    let before = dump(&mut f);
    call_migrate::<_, _, _, Empty>(&mut f, &env(), b"{}").unwrap().unwrap();
    let after = dump(&mut f);
    assert_eq!(before.len(), after.len());
    let changed: Vec<String> = before.iter().zip(&after).filter(|(x, y)| x != y).map(|(x, _)| String::from_utf8_lossy(&x.0).into()).collect();
    println!("migrated {} entries, changed only {changed:?}", after.len());
    assert_eq!(changed, ["config", "contract_info"]);

    let cfg = ask(&mut f, json!({"config":{}}));
    println!("config {cfg}");
    assert_eq!((cfg["owner"].as_str(), cfg["pair_code_id"].as_u64()), (Some(OWNER), Some(3435)));
    let pairs = ask(&mut f, json!({"pairs":{}}));
    assert_eq!(pairs["pairs"].as_array().unwrap().len(), 2);
    assert!(pairs.to_string().contains(LIVE_PAIR));
    let usdc = pairs["pairs"][1]["asset_infos"][1].clone();

    // Every owner-only message stays closed to strangers.
    let who = "terra1kefa2zgjn45ctj32d3tje5jdwus7px6n2klgzl";
    let luna = json!({"native_token":{"denom":"uluna"}});
    let roar = json!({"token":{"contract_addr":ROAR}});
    let fees = |p: &str, s: &str| json!({"protocol_fee":{"share":p},"swap_fee":{"share":s},"burn_fee":{"share":"0"}});
    let owner_only = [
        json!({"update_config":{"owner":who}}),
        json!({"update_pair_config":{"pair_addr":LIVE_PAIR,"fee_collector_addr":who}}),
        json!({"update_trio_config":{"trio_addr":LIVE_PAIR,"owner":who}}),
        json!({"create_trio":{"asset_infos":[luna,usdc,roar],"pool_fees":fees("0.001","0.002"),"amp_factor":10,"token_factory_lp":true}}),
        json!({"migrate_pair":{"contract":LIVE_PAIR,"code_id":1}}),
        json!({"migrate_trio":{"contract":LIVE_PAIR,"code_id":1}}),
        json!({"remove_pair":{"asset_infos":[luna,usdc]}}),
        json!({"remove_trio":{"asset_infos":[luna,usdc,roar]}}),
        json!({"update_permissionless_pair_policy":{"max_total_fee":"0.5","min_protocol_fee":"0"}}),
    ];
    for m in &owner_only {
        assert_eq!(run(&mut f, who, &[], m.clone()).unwrap_err(), "Unauthorized", "{m}");
    }
    println!("{} owner-only messages refused for a stranger", owner_only.len());

    // A stranger registers a denom they hold; a taken one cannot be changed.
    let new = "ibc/NEWTOKEN";
    let add = |d: &str| json!({"add_native_token_decimals":{"denom":d,"decimals":6}});
    println!("register without holding: {}", run(&mut f, who, &[], add(new)).unwrap_err());
    println!("change uluna:             {}", run(&mut f, who, &[coin(1, "uluna")], add("uluna")).unwrap_err());
    run(&mut f, who, &[coin(1, new)], add(new)).unwrap();

    // What the chain would answer when the factory asks itself and the cw20.
    for d in ["uluna", new, usdc["native_token"]["denom"].as_str().unwrap()] {
        let m = json!({"native_token_decimals":{"denom":d}});
        let v = ask(&mut f, m.clone());
        q.0.borrow_mut().insert(m.to_string(), v);
    }
    q.0.borrow_mut().insert(json!({"token_info":{}}).to_string(), json!({"name":"Lion DAO","symbol":"ROAR","decimals":6,"total_supply":"1"}));

    let create = |x: &Value, y: &Value, fee: Value, t: Value, tf: bool| json!({"create_pair":{"asset_infos":[x,y],"pool_fees":fee,"pair_type":t,"token_factory_lp":tf}});
    let xyk = || json!("constant_product");
    let new = json!({"native_token":{"denom":new}});
    let unknown = json!({"native_token":{"denom":"ibc/UNKNOWN"}});
    let upper = json!({"token":{"contract_addr":ROAR.to_uppercase()}});
    for (what, m) in [
        ("stable pool", create(&luna, &roar, fees("0.001", "0.002"), json!({"stable_swap":{"amp":100}}), true)),
        ("2% fee", create(&luna, &roar, fees("0.001", "0.019"), xyk(), true)),
        ("no protocol fee", create(&luna, &roar, fees("0", "0.003"), xyk(), true)),
        ("cw20 LP (free)", create(&luna, &roar, fees("0.001", "0.002"), xyk(), false)),
        ("existing LUNA-USDC", create(&luna, &usdc, fees("0.001", "0.002"), xyk(), true)),
        ("same token twice", create(&roar, &roar, fees("0.001", "0.002"), xyk(), true)),
        ("same token, other case", create(&roar, &upper, fees("0.001", "0.002"), xyk(), true)),
        ("unregistered denom", create(&luna, &unknown, fees("0.001", "0.002"), xyk(), true)),
    ] {
        println!("refused {what}: {}", run(&mut f, who, &[coin(10_000_000, "uluna")], m).unwrap_err());
    }

    for (what, other) in [("LUNA-ROAR", &roar), ("LUNA-new denom", &new)] {
        let r = run(&mut f, who, &[coin(10_000_000, "uluna")], create(&luna, other, fees("0.001", "0.002"), xyk(), true)).unwrap();
        assert_eq!(r.messages.len(), 1);
        let m = serde_json::to_value(&r.messages[0].msg).unwrap()["wasm"]["instantiate"].clone();
        assert_eq!((m["code_id"].as_u64(), &m["funds"]), (Some(3435), &json!([{"denom":"uluna","amount":"10000000"}])));
        // The pair code that is live on Terra accepts exactly what the new factory sends.
        let mut p = vm(pair_wasm, &q);
        let init = Binary::from_base64(m["msg"].as_str().unwrap()).unwrap();
        let pr: Response<Empty> = call_instantiate(&mut p, &env(), &mock_info(LIVE_PAIR, &[coin(10_000_000, "uluna")]), &init).unwrap().unwrap();
        println!("stranger opened {what}: {} -> live pair code sends {}", m["label"], serde_json::to_string(&pr.messages[0].msg).unwrap().chars().take(80).collect::<String>());

        // The pair's answer is registered, as the chain would do in the reply.
        let info = ask(&mut p, json!({"pair":{}}));
        q.0.borrow_mut().insert(json!({"pair":{}}).to_string(), info);
        let addr = "terra1ecgazyd0waaj3g7l9cmy5gulhxkps2gmxu9ghducvuypjq68mq2s5lvsct";
        let mut data = vec![10, addr.len() as u8];
        data.extend(addr.as_bytes());
        let reply = json!({"id":1,"result":{"ok":{"events":[],"data":Binary(data)}}});
        call_reply::<_, _, _, Empty>(&mut f, &env(), &serde_json::from_value(reply).unwrap()).unwrap().unwrap();
        let listed = ask(&mut f, json!({"pair":{"asset_infos":[luna,other]}}));
        assert_eq!(listed["contract_addr"], addr);
        assert!(run(&mut f, who, &[coin(10_000_000, "uluna")], create(&luna, other, fees("0.001", "0.002"), xyk(), true)).unwrap_err().contains("already exist"));
    }
    // The owner can still undo a pool someone opened.
    run(&mut f, OWNER, &[], json!({"remove_pair":{"asset_infos":[luna,new]}})).unwrap();
    run(&mut f, OWNER, &[], create(&luna, &new, fees("0.0002", "0.0008"), json!({"stable_swap":{"amp":100}}), true)).unwrap();
    println!("owner replaced a stranger's pool. ALL PASS");
}
