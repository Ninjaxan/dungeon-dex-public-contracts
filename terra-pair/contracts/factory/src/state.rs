use cosmwasm_schema::cw_serde;
use cosmwasm_std::{Addr, Api, CanonicalAddr, Coin, Decimal, Order, StdResult, Storage};
use cw_storage_plus::{Bound, Item, Map};
use dungeon_dex_std::pool_network::asset::{
    AssetInfoRaw, PairInfo, PairInfoRaw, PairType, TrioInfo, TrioInfoRaw,
};

#[cw_serde]
pub struct Config {
    pub owner: CanonicalAddr,
    pub fee_collector_addr: Addr,
    pub pair_code_id: u64,
    pub trio_code_id: u64,
    pub token_code_id: u64,
    /// Fee required to create a new pair — anti-spam, forwarded to fee_collector_addr.
    pub pair_creation_fee: Coin,
}

pub const CONFIG: Item<Config> = Item::new("config");

/// Restrictions applied to `CreatePair` when the sender is not the factory owner (audit A-1).
/// Stored separately from [Config] so existing deployments keep a readable `Config`; when the
/// item is absent, [PermissionlessPairPolicy::default] applies.
#[cw_serde]
pub struct PermissionlessPairPolicy {
    /// Maximum aggregate pool fee (protocol + swap + burn) a non-owner may set.
    pub max_total_fee: Decimal,
    /// Minimum protocol fee a non-owner must set.
    pub min_protocol_fee: Decimal,
}

/// Default maximum aggregate pool fee for permissionless pairs: 1%.
pub const DEFAULT_PERMISSIONLESS_MAX_TOTAL_FEE: Decimal = Decimal::percent(1);
/// Default minimum protocol fee for permissionless pairs: 0.1%.
pub const DEFAULT_PERMISSIONLESS_MIN_PROTOCOL_FEE: Decimal = Decimal::permille(1);

impl Default for PermissionlessPairPolicy {
    fn default() -> Self {
        Self {
            max_total_fee: DEFAULT_PERMISSIONLESS_MAX_TOTAL_FEE,
            min_protocol_fee: DEFAULT_PERMISSIONLESS_MIN_PROTOCOL_FEE,
        }
    }
}

pub const PERMISSIONLESS_POLICY: Item<PermissionlessPairPolicy> =
    Item::new("permissionless_pair_policy");

/// Loads the permissionless pair policy, falling back to the defaults when it was never set.
pub fn load_permissionless_policy(storage: &dyn Storage) -> StdResult<PermissionlessPairPolicy> {
    Ok(PERMISSIONLESS_POLICY.may_load(storage)?.unwrap_or_default())
}

#[cw_serde]
pub struct TmpPairInfo {
    pub pair_key: Vec<u8>,
    pub asset_infos: [AssetInfoRaw; 2],
    pub asset_decimals: [u8; 2],
    pub pair_type: PairType,
}

pub const TMP_PAIR_INFO: Item<TmpPairInfo> = Item::new("tmp_pair_info");
pub const PAIRS: Map<&[u8], PairInfoRaw> = Map::new("pair_info");

pub fn pair_key(asset_infos: &[AssetInfoRaw; 2]) -> Vec<u8> {
    let mut asset_infos = asset_infos.to_vec();
    asset_infos.sort_by(|a, b| a.as_bytes().cmp(b.as_bytes()));

    [asset_infos[0].as_bytes(), asset_infos[1].as_bytes()].concat()
}

#[cw_serde]
pub struct TmpTrioInfo {
    pub trio_key: Vec<u8>,
    pub asset_infos: [AssetInfoRaw; 3],
    pub asset_decimals: [u8; 3],
}

pub const TMP_TRIO_INFO: Item<TmpTrioInfo> = Item::new("tmp_trio_info");
pub const TRIOS: Map<&[u8], TrioInfoRaw> = Map::new("trio_info");

pub fn trio_key(asset_infos: &[AssetInfoRaw; 3]) -> Vec<u8> {
    let mut asset_infos = asset_infos.to_vec();
    asset_infos.sort_by(|a, b| a.as_bytes().cmp(b.as_bytes()));

    [
        asset_infos[0].as_bytes(),
        asset_infos[1].as_bytes(),
        asset_infos[2].as_bytes(),
    ]
    .concat()
}

// settings for pagination
const MAX_LIMIT: u32 = 30;
const DEFAULT_LIMIT: u32 = 10;
pub fn read_pairs(
    storage: &dyn Storage,
    api: &dyn Api,
    start_after: Option<[AssetInfoRaw; 2]>,
    limit: Option<u32>,
) -> StdResult<Vec<PairInfo>> {
    let limit = limit.unwrap_or(DEFAULT_LIMIT).min(MAX_LIMIT) as usize;
    let start = calc_range_start(start_after).map(Bound::ExclusiveRaw);

    PAIRS
        .range(storage, start, None, Order::Ascending)
        .take(limit)
        .map(|item| {
            let (_, v) = item?;
            v.to_normal(api)
        })
        .collect::<StdResult<Vec<PairInfo>>>()
}

// this will set the first key after the provided key, by appending a 1 byte
fn calc_range_start(start_after: Option<[AssetInfoRaw; 2]>) -> Option<Vec<u8>> {
    start_after.map(|asset_infos| {
        let mut asset_infos = asset_infos.to_vec();
        asset_infos.sort_by(|a, b| a.as_bytes().cmp(b.as_bytes()));

        let mut v = [asset_infos[0].as_bytes(), asset_infos[1].as_bytes()]
            .concat()
            .as_slice()
            .to_vec();
        v.push(1);
        v
    })
}

pub fn read_trios(
    storage: &dyn Storage,
    api: &dyn Api,
    start_after: Option<[AssetInfoRaw; 3]>,
    limit: Option<u32>,
) -> StdResult<Vec<TrioInfo>> {
    let limit = limit.unwrap_or(DEFAULT_LIMIT).min(MAX_LIMIT) as usize;
    let start = trio_calc_range_start(start_after).map(Bound::ExclusiveRaw);

    TRIOS
        .range(storage, start, None, Order::Ascending)
        .take(limit)
        .map(|item| {
            let (_, v) = item?;
            v.to_normal(api)
        })
        .collect::<StdResult<Vec<TrioInfo>>>()
}

// this will set the first key after the provided key, by appending a 1 byte
fn trio_calc_range_start(start_after: Option<[AssetInfoRaw; 3]>) -> Option<Vec<u8>> {
    start_after.map(|asset_infos| {
        let mut asset_infos = asset_infos.to_vec();
        asset_infos.sort_by(|a, b| a.as_bytes().cmp(b.as_bytes()));

        let mut v = [
            asset_infos[0].as_bytes(),
            asset_infos[1].as_bytes(),
            asset_infos[2].as_bytes(),
        ]
        .concat()
        .as_slice()
        .to_vec();
        v.push(1);
        v
    })
}

// key : asset info / value: decimals
pub const ALLOW_NATIVE_TOKENS: Map<&[u8], u8> = Map::new("allow_native_token");
pub fn add_allow_native_token(
    storage: &mut dyn Storage,
    denom: String,
    decimals: u8,
) -> StdResult<()> {
    ALLOW_NATIVE_TOKENS.save(storage, denom.as_bytes(), &decimals)
}

#[cfg(test)]
mod allow_native_token {

    use dungeon_dex_std::pool_network::mock_querier::mock_dependencies;

    use super::*;

    #[test]
    fn normal() {
        let mut deps = mock_dependencies(&[]);
        let denom = "uluna".to_string();
        let decimals = 6u8;

        add_allow_native_token(deps.as_mut().storage, denom.to_string(), decimals).unwrap();

        assert_eq!(
            decimals,
            ALLOW_NATIVE_TOKENS
                .load(deps.as_ref().storage, denom.as_bytes())
                .unwrap()
        )
    }

    #[test]
    fn duplicate_register_will_append() {
        let mut deps = mock_dependencies(&[]);
        let denom = "uluna".to_string();

        add_allow_native_token(deps.as_mut().storage, denom.to_string(), 6u8).unwrap();

        assert_eq!(
            ALLOW_NATIVE_TOKENS
                .load(deps.as_ref().storage, denom.as_bytes())
                .unwrap(),
            6u8
        );

        add_allow_native_token(deps.as_mut().storage, denom.to_string(), 7u8).unwrap();
        assert_eq!(
            ALLOW_NATIVE_TOKENS
                .load(deps.as_ref().storage, denom.as_bytes())
                .unwrap(),
            7u8
        );
    }
}
