use cosmwasm_std::StdError;
use semver::Version;
use thiserror::Error;

#[derive(Error, Debug)]
pub enum ContractError {
    #[error("{0}")]
    Std(#[from] StdError),

    #[error("Semver parsing error: {0}")]
    SemVer(String),

    #[error("Attempt to migrate to version {new_version}, but contract is on a higher version {current_version}")]
    MigrateInvalidVersion {
        new_version: Version,
        current_version: Version,
    },

    #[error("The provided assets are both the same")]
    SameAsset {},

    #[error("{asset} is invalid")]
    InvalidAsset { asset: String },

    #[error("Pair already exist")]
    ExistingPair {},

    #[error("Pair doesn't exist")]
    UnExistingPair {},

    #[error("Trio already exist")]
    ExistingTrio {},

    #[error("Trio doesn't exist")]
    NonExistantTrio {},

    #[error("A balance greater than zero is required by the factory to verify the asset")]
    InvalidVerificationBalance {},

    #[error("Unauthorized")]
    Unauthorized {},

    #[error("Attempt to migrate a pool to a different type. Make sure you are using the write Migrate message, e.g. MigratePair or MigrateTrio for pairs and trios respectively.")]
    MigratingWrongPool {},

    #[error("Insufficient pair creation fee — expected {expected} {denom}, got {got}")]
    InsufficientPairCreationFee {
        expected: String,
        denom: String,
        got: String,
    },

    #[error("This factory only opens pools with a token factory LP denom")]
    TokenFactoryLpRequired {},

    #[error("{denom} is already registered; only the factory owner can change it")]
    DenomAlreadyRegistered { denom: String },

    #[error("Invalid decimals {decimals}: the maximum is {max}")]
    InvalidDecimals { decimals: u8, max: u8 },

    #[error("Only the factory owner can create StableSwap pairs")]
    StableSwapPairOwnerOnly {},

    #[error("Total pool fee {total_fee} exceeds the maximum of {max_fee} allowed for permissionless pair creation")]
    PermissionlessPoolFeeTooHigh { total_fee: String, max_fee: String },

    #[error("Protocol fee {protocol_fee} is below the minimum of {min_protocol_fee} required for permissionless pair creation")]
    PermissionlessProtocolFeeTooLow {
        protocol_fee: String,
        min_protocol_fee: String,
    },

    #[error("Invalid permissionless pair policy: max_total_fee ({max_total_fee}) and min_protocol_fee ({min_protocol_fee}) must be below 100%, and min_protocol_fee must not exceed max_total_fee")]
    InvalidPermissionlessPairPolicy {
        max_total_fee: String,
        min_protocol_fee: String,
    },

    #[error("Invalid StableSwap amp {amp}: must be between {min} and {max}")]
    InvalidStableSwapAmp { amp: u64, min: u64, max: u64 },

    #[error("StableSwap pairs require both assets to have the same decimals, got {decimals_0} and {decimals_1}")]
    StableSwapDecimalsMismatch { decimals_0: u8, decimals_1: u8 },
}

impl From<semver::Error> for ContractError {
    fn from(err: semver::Error) -> Self {
        Self::SemVer(err.to_string())
    }
}
