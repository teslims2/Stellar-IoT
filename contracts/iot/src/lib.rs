#![no_std]

use soroban_sdk::{
    contract, contractimpl, contracttype, symbol_short, token, Address, Env, Symbol,
};

const FEE_DENOMINATOR: i128 = 10_000;
/// Timelock delay in ledgers (~5 seconds each; 120 ledgers ≈ 10 minutes).
const UNPAUSE_TIMELOCK_LEDGERS: u32 = 120;

#[contracttype]
#[derive(Clone)]
pub struct DevicePrice {
    pub device_id: Symbol,
    pub price: i128,
}

#[contracttype]
pub enum DataKey {
    Admin,
    PlatformFeeBps,
    PlatformFeeBalance(Address),
    DevicePrice(Symbol),
    DeviceOwner(Symbol),
    Paused,
    UnpauseAfter,
}

#[contract]
pub struct IotContract;

#[contractimpl]
impl IotContract {
    /// Initialize contract admin and platform fee in basis points.
    pub fn initialize(env: Env, admin: Address, platform_fee_bps: i128) {
        if env.storage().instance().has(&DataKey::Admin) {
            panic!("already initialized");
        }

        admin.require_auth();
        Self::validate_platform_fee(platform_fee_bps);

        env.storage().instance().set(&DataKey::Admin, &admin);
        env.storage()
            .instance()
            .set(&DataKey::PlatformFeeBps, &platform_fee_bps);
    }

    /// Update the platform fee. Only the contract admin can call this.
    pub fn set_platform_fee(env: Env, admin: Address, platform_fee_bps: i128) {
        Self::require_admin(env.clone(), admin);
        Self::validate_platform_fee(platform_fee_bps);

        env.storage()
            .instance()
            .set(&DataKey::PlatformFeeBps, &platform_fee_bps);
    }

    /// Get the configured platform fee in basis points.
    pub fn get_platform_fee(env: Env) -> i128 {
        env.storage()
            .instance()
            .get(&DataKey::PlatformFeeBps)
            .unwrap_or(0)
    }

    /// Get the accumulated platform fee balance for a token.
    pub fn get_platform_fee_balance(env: Env, token: Address) -> i128 {
        env.storage()
            .instance()
            .get(&DataKey::PlatformFeeBalance(token))
            .unwrap_or(0)
    }

    /// Initialize device with price and owner.
    pub fn init_device(env: Env, device_id: Symbol, price: i128, owner: Address) {
        if price <= 0 {
            panic!("price must be positive");
        }

        owner.require_auth();

        env.storage()
            .instance()
            .set(&DataKey::DevicePrice(device_id.clone()), &price);
        env.storage()
            .instance()
            .set(&DataKey::DeviceOwner(device_id), &owner);
    }

    /// Get device price.
    pub fn get_device_price(env: Env, device_id: Symbol) -> i128 {
        env.storage()
            .instance()
            .get(&DataKey::DevicePrice(device_id))
            .unwrap_or(0)
    }

    /// Get device owner.
    pub fn get_device_owner(env: Env, device_id: Symbol) -> Option<Address> {
        env.storage()
            .instance()
            .get(&DataKey::DeviceOwner(device_id))
    }

    /// Returns true if the contract is currently paused.
    pub fn is_paused(env: Env) -> bool {
        env.storage()
            .instance()
            .get(&DataKey::Paused)
            .unwrap_or(false)
    }

    /// Pause the contract immediately. Only admin.
    pub fn pause(env: Env, admin: Address) {
        Self::require_admin(env.clone(), admin);
        env.storage().instance().set(&DataKey::Paused, &true);
        // Clear any pending unpause schedule
        env.storage().instance().remove(&DataKey::UnpauseAfter);
        env.events()
            .publish((symbol_short!("Paused"),), env.ledger().sequence());
    }

    /// Schedule an unpause after a timelock delay. Only admin.
    /// The actual unpause takes effect once `unpause_execute` is called after
    /// the delay has elapsed.
    pub fn unpause_schedule(env: Env, admin: Address) {
        Self::require_admin(env.clone(), admin);
        if !Self::is_paused(env.clone()) {
            panic!("not paused");
        }
        let ready_at = env.ledger().sequence() + UNPAUSE_TIMELOCK_LEDGERS;
        env.storage()
            .instance()
            .set(&DataKey::UnpauseAfter, &ready_at);
    }

    /// Execute the unpause after the timelock has elapsed. Only admin.
    pub fn unpause(env: Env, admin: Address) {
        Self::require_admin(env.clone(), admin);
        let ready_at: u32 = env
            .storage()
            .instance()
            .get(&DataKey::UnpauseAfter)
            .unwrap_or_else(|| panic!("unpause not scheduled"));
        if env.ledger().sequence() < ready_at {
            panic!("timelock not elapsed");
        }
        env.storage().instance().set(&DataKey::Paused, &false);
        env.storage().instance().remove(&DataKey::UnpauseAfter);
        env.events()
            .publish((symbol_short!("Unpaused"),), env.ledger().sequence());
    }

    /// Process payment for device access, sending net revenue to the owner and retaining platform fees.
    pub fn request_access(
        env: Env,
        device_id: Symbol,
        user: Address,
        token: Address,
        amount: i128,
    ) -> bool {
        if Self::is_paused(env.clone()) {
            panic!("contract is paused");
        }

        user.require_auth();

        let price = Self::get_device_price(env.clone(), device_id.clone());
        if price <= 0 || amount < price {
            return false;
        }

        let owner = Self::get_device_owner(env.clone(), device_id.clone())
            .unwrap_or_else(|| panic!("device owner not found"));
        let fee_bps = Self::get_platform_fee(env.clone());
        let platform_fee = amount * fee_bps / FEE_DENOMINATOR;
        let owner_amount = amount - platform_fee;
        let contract_address = env.current_contract_address();
        let token_client = token::Client::new(&env, &token);

        if owner_amount > 0 {
            token_client.transfer(&user, &owner, &owner_amount);
        }
        if platform_fee > 0 {
            token_client.transfer(&user, &contract_address, &platform_fee);
            let fee_key = DataKey::PlatformFeeBalance(token.clone());
            let current_fee_balance = Self::get_platform_fee_balance(env.clone(), token.clone());
            env.storage()
                .instance()
                .set(&fee_key, &(current_fee_balance + platform_fee));
        }

        env.events().publish(
            (symbol_short!("payment"), device_id.clone()),
            (
                user.clone(),
                owner.clone(),
                amount,
                owner_amount,
                platform_fee,
            ),
        );
        env.events()
            .publish((symbol_short!("access"), device_id), user);

        true
    }

    /// Backwards-compatible alias for request_access.
    pub fn pay(env: Env, device_id: Symbol, user: Address, token: Address, amount: i128) -> bool {
        Self::request_access(env, device_id, user, token, amount)
    }

    /// Withdraw accumulated platform fees. Only the contract admin can call this.
    pub fn withdraw_platform_fees(
        env: Env,
        admin: Address,
        token: Address,
        to: Address,
        amount: i128,
    ) {
        Self::require_admin(env.clone(), admin);
        if amount <= 0 {
            panic!("withdraw amount must be positive");
        }

        let fee_key = DataKey::PlatformFeeBalance(token.clone());
        let current_fee_balance = Self::get_platform_fee_balance(env.clone(), token.clone());
        if amount > current_fee_balance {
            panic!("insufficient platform fees");
        }

        env.storage()
            .instance()
            .set(&fee_key, &(current_fee_balance - amount));
        token::Client::new(&env, &token).transfer(&env.current_contract_address(), &to, &amount);
    }

    fn require_admin(env: Env, admin: Address) {
        admin.require_auth();
        let stored_admin: Address = env
            .storage()
            .instance()
            .get(&DataKey::Admin)
            .unwrap_or_else(|| panic!("contract not initialized"));
        if admin != stored_admin {
            panic!("admin required");
        }
    }

    fn validate_platform_fee(platform_fee_bps: i128) {
        if platform_fee_bps < 0 || platform_fee_bps > FEE_DENOMINATOR {
            panic!("invalid platform fee");
        }
    }
}

#[cfg(test)]
mod test {
    use super::*;
    use soroban_sdk::{testutils::{Address as _, Ledger}, token, Address, Env};

    fn setup() -> (
        Env,
        IotContractClient<'static>,
        Address,
        token::StellarAssetClient<'static>,
        Address,
    ) {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register_contract(None, IotContract);
        let client = IotContractClient::new(&env, &contract_id);
        let admin = Address::generate(&env);
        let token_admin = Address::generate(&env);
        let token_id = env
            .register_stellar_asset_contract_v2(token_admin.clone())
            .address();
        let asset_client = token::StellarAssetClient::new(&env, &token_id);

        client.initialize(&admin, &500i128);

        (env, client, token_id, asset_client, admin)
    }

    #[test]
    fn test_init_device() {
        let (env, client, _, _, _) = setup();
        let device_id = symbol_short!("device1");
        let price = 1000i128;
        let owner = Address::generate(&env);

        client.init_device(&device_id, &price, &owner);

        let stored_price = client.get_device_price(&device_id);
        let stored_owner = client.get_device_owner(&device_id).unwrap();
        assert_eq!(stored_price, price);
        assert_eq!(stored_owner, owner);
    }

    #[test]
    fn test_valid_payment_splits_revenue() {
        let (env, client, token_id, asset_client, _) = setup();
        let token_client = token::Client::new(&env, &token_id);
        let device_id = symbol_short!("device1");
        let price = 1000i128;
        let owner = Address::generate(&env);
        let user = Address::generate(&env);

        client.init_device(&device_id, &price, &owner);
        asset_client.mint(&user, &price);

        let result = client.request_access(&device_id, &user, &token_id, &price);

        assert!(result);
        assert_eq!(token_client.balance(&owner), 950);
        assert_eq!(token_client.balance(&client.address), 50);
        assert_eq!(client.get_platform_fee_balance(&token_id), 50);
    }

    #[test]
    fn test_invalid_payment_amount() {
        let (env, client, token_id, asset_client, _) = setup();
        let device_id = symbol_short!("device1");
        let price = 1000i128;
        let owner = Address::generate(&env);
        let user = Address::generate(&env);

        client.init_device(&device_id, &price, &owner);
        asset_client.mint(&user, &500i128);

        let result = client.request_access(&device_id, &user, &token_id, &500i128);
        assert!(!result);
    }

    #[test]
    fn test_nonexistent_device() {
        let (_env, client, _, _, _) = setup();
        let device_id = symbol_short!("unknown");

        let price = client.get_device_price(&device_id);
        let owner = client.get_device_owner(&device_id);
        assert_eq!(price, 0);
        assert!(owner.is_none());
    }

    #[test]
    fn test_admin_withdraws_platform_fees() {
        let (env, client, token_id, asset_client, admin) = setup();
        let token_client = token::Client::new(&env, &token_id);
        let device_id = symbol_short!("device1");
        let price = 1000i128;
        let owner = Address::generate(&env);
        let user = Address::generate(&env);
        let recipient = Address::generate(&env);
        client.init_device(&device_id, &price, &owner);
        asset_client.mint(&user, &price);
        client.request_access(&device_id, &user, &token_id, &price);

        client.withdraw_platform_fees(&admin, &token_id, &recipient, &50i128);

        assert_eq!(token_client.balance(&recipient), 50);
        assert_eq!(client.get_platform_fee_balance(&token_id), 0);
    }

    // ── Pause tests ──────────────────────────────────────────────────────────

    #[test]
    fn test_pause_blocks_request_access() {
        let (env, client, token_id, asset_client, admin) = setup();
        let device_id = symbol_short!("device1");
        let owner = Address::generate(&env);
        let user = Address::generate(&env);
        client.init_device(&device_id, &1000i128, &owner);
        asset_client.mint(&user, &1000i128);

        client.pause(&admin);
        assert!(client.is_paused());

        let result = client.try_request_access(&device_id, &user, &token_id, &1000i128);
        assert!(result.is_err());
    }

    #[test]
    fn test_read_functions_allowed_when_paused() {
        let (env, client, token_id, _, admin) = setup();
        let device_id = symbol_short!("device1");
        let owner = Address::generate(&env);
        client.init_device(&device_id, &500i128, &owner);

        client.pause(&admin);

        // Read-only calls must succeed while paused
        assert_eq!(client.get_device_price(&device_id), 500);
        assert!(client.get_device_owner(&device_id).is_some());
        assert_eq!(client.get_platform_fee_balance(&token_id), 0);
        assert!(client.is_paused());
    }

    #[test]
    fn test_unpause_timelock() {
        let (env, client, _, _, admin) = setup();

        client.pause(&admin);
        client.unpause_schedule(&admin);

        // Attempting unpause before timelock elapses must fail
        let early = client.try_unpause(&admin);
        assert!(early.is_err());

        // Advance ledger past the timelock
        env.ledger().set_sequence_number(
            env.ledger().sequence() + UNPAUSE_TIMELOCK_LEDGERS,
        );

        client.unpause(&admin);
        assert!(!client.is_paused());
    }

    #[test]
    fn test_unpause_without_schedule_fails() {
        let (_env, client, _, _, admin) = setup();
        client.pause(&admin);

        // unpause without calling unpause_schedule first must fail
        let result = client.try_unpause(&admin);
        assert!(result.is_err());
    }

    #[test]
    fn test_non_admin_cannot_pause() {
        let (env, client, _, _, _) = setup();
        let attacker = Address::generate(&env);

        let result = client.try_pause(&attacker);
        assert!(result.is_err());
    }

    #[test]
    fn test_payment_works_after_unpause() {
        let (env, client, token_id, asset_client, admin) = setup();
        let token_client = token::Client::new(&env, &token_id);
        let device_id = symbol_short!("device1");
        let owner = Address::generate(&env);
        let user = Address::generate(&env);
        client.init_device(&device_id, &1000i128, &owner);
        asset_client.mint(&user, &1000i128);

        client.pause(&admin);
        client.unpause_schedule(&admin);
        env.ledger().set_sequence_number(
            env.ledger().sequence() + UNPAUSE_TIMELOCK_LEDGERS,
        );
        client.unpause(&admin);

        let result = client.request_access(&device_id, &user, &token_id, &1000i128);
        assert!(result);
        assert_eq!(token_client.balance(&owner), 950);
    }
}
