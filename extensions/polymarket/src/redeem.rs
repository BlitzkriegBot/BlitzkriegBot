//! On-chain redemption of settled positions (issue #175).
//!
//! A position that survives to its market's resolution does not become USDC on
//! its own: the winning conditional tokens have to be burned against the CTF
//! contract before the collateral lands in the wallet. This module is the venue
//! half of that — the core books the settlement and hands over a
//! [`RedemptionRequest`]; this module turns it into a transaction and reports
//! the tx hash + block back.
//!
//! Everything Polymarket-specific lives here: the chain's contract addresses,
//! the binary index sets, the NegRisk adapter branch, the operator-approval the
//! adapter needs and the signer/holder check. The core only ever sees the
//! market-api DTOs.
//!
//! Failure policy: a redemption that did not land is reported as a failure, never
//! as a success — a fabricated tx hash would be worse than a loud error, since
//! the core would then book cash that does not exist. The core owns the alert
//! and the retry schedule; this module only classifies whether a retry could
//! ever help (`manual`).

use alloy::primitives::{Bytes, keccak256};
use alloy::providers::{Provider, ProviderBuilder};
use alloy::rpc::types::Log;
use alloy::signers::Signer as _;
use alloy::signers::local::{LocalSigner, PrivateKeySigner};
use alloy::sol_types::SolCall as _;
use anyhow::Context as _;
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE;
use blitzkrieg_bk_contract::{RedemptionFailure, RedemptionRequest, RedemptionResult};
use hmac::{Hmac, Mac as _};
use polymarket_client_sdk_v2::ctf::Client as CtfClient;
use polymarket_client_sdk_v2::ctf::types::{RedeemNegRiskRequest, RedeemPositionsRequest};
use polymarket_client_sdk_v2::types::{Address, B256, U256};
use polymarket_client_sdk_v2::{ContractConfig, POLYGON, contract_config, derive_proxy_wallet};
use rust_decimal::Decimal;
use sha2::Sha256;
use std::str::FromStr;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

#[allow(clippy::too_many_arguments)]
mod sol_bindings {
    alloy::sol! {
        #[sol(rpc)]
        interface IERC1155Positions {
            /// The operator approval the NegRisk adapter needs before it can move
            /// the holder's position tokens.
            function isApprovedForAll(address owner, address operator) external view returns (bool);
            function balanceOf(address account, uint256 id) external view returns (uint256);
            function getCollectionId(bytes32 parentCollectionId, bytes32 conditionId, uint256 indexSet) external view returns (bytes32);
            function getPositionId(address collateralToken, bytes32 collectionId) external view returns (uint256);
        }

        #[sol(rpc)]
        interface IGnosisSafe {
            function isOwner(address owner) external view returns (bool);
            function getThreshold() external view returns (uint256);
            function execTransaction(
                address to,
                uint256 value,
                bytes calldata data,
                uint8 operation,
                uint256 safeTxGas,
                uint256 baseGas,
                uint256 gasPrice,
                address gasToken,
                address refundReceiver,
                bytes memory signatures
            ) external payable returns (bool success);
        }

        interface IConditionalTokens {
            function redeemPositions(
                address collateralToken,
                bytes32 parentCollectionId,
                bytes32 conditionId,
                uint256[] calldata indexSets
            ) external;

            function mergePositions(
                address collateralToken,
                bytes32 parentCollectionId,
                bytes32 conditionId,
                uint256[] calldata partition,
                uint256 amount
            ) external;
        }

        interface INegRiskAdapter {
            function redeemPositions(bytes32 conditionId, uint256[] calldata amounts) external;
        }

        /// Polymarket Magic Link Proxy Wallet Factory (CallType: INVALID=0, CALL=1, DELEGATECALL=2).
        #[sol(rpc)]
        interface IProxyWalletFactory {
            struct ProxyCall {
                uint8 typeCode;
                address to;
                uint256 value;
                bytes data;
            }

            function proxy(ProxyCall[] calldata calls) external payable returns (bytes[] memory returnValues);
        }

        /// The collateral transfer a successful redemption emits. Decoded from the
        /// receipt so "the transaction mined" can be told apart from "the wallet
        /// was paid".
        event Transfer(address indexed from, address indexed to, uint256 value);
    }
}
use sol_bindings::{
    IConditionalTokens, IERC1155Positions, IGnosisSafe, INegRiskAdapter, IProxyWalletFactory,
    Transfer,
};

/// Canonical Polymarket Proxy Wallet Factory on Polygon mainnet (Google/Magic Link wallets).
pub const PROXY_WALLET_FACTORY_ADDRESS: &str = "0xaB45c5A4B0c941a2F231C04C3f49182e1A254052";
/// `ProxyCall.typeCode` for a standard `CALL` (1 = CALL, 2 = DELEGATECALL).
pub const PROXY_CALL_TYPE_CALL: u8 = 1;
/// Default Polymarket Builder Relayer v2 endpoint (Option B gasless fallback).
pub const DEFAULT_RELAYER_URL: &str = "https://relayer-v2.polymarket.com";
pub const RELAYER_URL_VAR: &str = "POLYMARKET_RELAYER_URL";
pub const BUILDER_API_KEY_VAR: &str = "POLYMARKET_BUILDER_API_KEY";
pub const BUILDER_KEY_ALIAS_VAR: &str = "POLYMARKET_BUILDER_KEY";
pub const BUILDER_SECRET_VAR: &str = "POLYMARKET_BUILDER_SECRET";
pub const BUILDER_PASSPHRASE_VAR: &str = "POLYMARKET_BUILDER_PASSPHRASE";
/// Canonical Polygon RelayHub address used by Polymarket Magic Link GSN-style proxy payloads.
const POLYGON_RELAY_HUB: &str = "0xD216153c06E857cD7f7266770aF1d1C8b77eA691";
const RELAYER_POLL_ATTEMPTS: usize = 25;
const RELAYER_POLL_INTERVAL_MS: u64 = 2_000;
const RPC_CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const RPC_CALL_TIMEOUT: Duration = Duration::from_secs(20);
const RPC_RECEIPT_TIMEOUT: Duration = Duration::from_secs(120);

/// Redemption is an extra on-chain subsystem, so it is opt-out by environment:
/// an operator on a shared RPC or one who redeems by hand can switch it off.
pub const REDEEM_ENABLED_VAR: &str = "POLYMARKET_REDEEM_ENABLED";
/// JSON-RPC endpoint used to sign and send the redeem transaction. No default:
/// sending a mainnet transaction through a public endpoint without the
/// operator's knowledge is not something this code does on its own.
pub const RPC_URL_VAR: &str = "POLYGON_RPC_URL";

/// How far the collateral the receipt moved may sit from the payout the ledger
/// booked. One cent: the same tolerance `reconcile.rs` uses against the venue's
/// reported free cash, because the credit the core books has to match the cash
/// the venue actually holds or the accounting audit halts the bot.
pub const PAYOUT_TOLERANCE_USD: Decimal = rust_decimal_macros::dec!(0.01);

/// How a redemption attempt ended, before it becomes a [`RedemptionResult`].
///
/// `ManualRequired` is deliberately distinct from `Failed`: it is a condition no
/// retry can change, and conflating the two would either hammer a hopeless call
/// or hide a fixable one.
#[derive(Debug, Clone, PartialEq)]
pub enum RedeemOutcome {
    Confirmed {
        tx_hash: String,
        block_number: Option<u64>,
        /// Collateral the receipt actually moved to the holder, in USDC.
        paid_usd: Decimal,
    },
    Failed {
        message: String,
        manual: bool,
    },
}

/// The redeem path's configuration, read from the environment once.
#[derive(Clone)]
pub struct RedeemConfig {
    pub enabled: bool,
    pub rpc_url: Option<String>,
    /// The address that actually holds the conditional tokens (the funder).
    pub holder: Address,
    /// The address that signs the transaction.
    pub signer: Address,
    /// Optional per-account private key (redacted in Debug). When `None`, falls
    /// back to `POLYMARKET_PRIVATE_KEY` in the process environment.
    pub private_key: Option<String>,
}

impl std::fmt::Debug for RedeemConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RedeemConfig")
            .field("enabled", &self.enabled)
            .field("rpc_url", &self.rpc_url.as_ref().map(|_| "<redacted>"))
            .field("holder", &self.holder)
            .field("signer", &self.signer)
            .field("has_private_key", &self.private_key.is_some())
            .finish()
    }
}

/// How on-chain CTF redemption / merge calls are dispatched for this account.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RedeemExecutionMode {
    /// Holder equals signer: submit direct EOA transactions against CTF / NegRisk.
    DirectEoa,
    /// Holder is a Polymarket Gnosis Safe proxy (`funder != signer`): verify
    /// 1-of-1 Safe ownership on-chain and execute atomically through
    /// `Safe.execTransaction` using a pre-validated owner signature (`v = 1`).
    GnosisSafeProxy { safe: Address, owner: Address },
}

/// Encode the 65-byte Gnosis Safe v=1 pre-validated signature (`msg.sender == owner`)
/// (`r = 32-byte zero-padded owner`, `s = 0`, `v = 1`).
pub fn encode_safe_prevalidated_signature(owner: Address) -> Bytes {
    let mut sig = [0u8; 65];
    sig[12..32].copy_from_slice(owner.as_slice());
    sig[64] = 1u8;
    Bytes::copy_from_slice(&sig)
}

/// ABI-encode a standard binary `IConditionalTokens::redeemPositions` call.
pub fn encode_ctf_redeem_calldata(collateral: Address, condition_id: B256) -> Bytes {
    let call = IConditionalTokens::redeemPositionsCall {
        collateralToken: collateral,
        parentCollectionId: B256::ZERO,
        conditionId: condition_id,
        indexSets: vec![U256::from(1u8), U256::from(2u8)],
    };
    Bytes::from(call.abi_encode())
}

/// ABI-encode a `INegRiskAdapter::redeemPositions` call.
pub fn encode_negrisk_redeem_calldata(condition_id: B256, amounts: Vec<U256>) -> Bytes {
    let call = INegRiskAdapter::redeemPositionsCall {
        conditionId: condition_id,
        amounts,
    };
    Bytes::from(call.abi_encode())
}

/// ABI-encode a standard binary `IConditionalTokens::mergePositions` call.
pub fn encode_ctf_merge_calldata(collateral: Address, condition_id: B256, amount: U256) -> Bytes {
    let call = IConditionalTokens::mergePositionsCall {
        collateralToken: collateral,
        parentCollectionId: B256::ZERO,
        conditionId: condition_id,
        partition: vec![U256::from(1u8), U256::from(2u8)],
        amount,
    };
    Bytes::from(call.abi_encode())
}

/// ABI-encode a single `CALL` batch through Polymarket's `ProxyWalletFactory::proxy`.
pub fn encode_magic_proxy_calldata(target: Address, inner_calldata: Bytes) -> Bytes {
    let call = IProxyWalletFactory::proxyCall {
        calls: vec![IProxyWalletFactory::ProxyCall {
            typeCode: PROXY_CALL_TYPE_CALL,
            to: target,
            value: U256::ZERO,
            data: inner_calldata,
        }],
    };
    Bytes::from(call.abi_encode())
}

/// Optional Polymarket Builder Relayer configuration (Option B gasless fallback).
#[derive(Clone)]
pub struct RelayerConfig {
    pub url: String,
    pub api_key: String,
    pub secret: String,
    pub passphrase: String,
}

impl std::fmt::Debug for RelayerConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RelayerConfig")
            .field("url", &self.url)
            .field("api_key", &"<redacted>")
            .field("secret", &"<redacted>")
            .field("passphrase", &"<redacted>")
            .finish()
    }
}

impl RelayerConfig {
    pub fn from_env() -> Option<Self> {
        let url = std::env::var(RELAYER_URL_VAR)
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| DEFAULT_RELAYER_URL.to_string());
        let api_key = std::env::var(BUILDER_API_KEY_VAR)
            .ok()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| {
                std::env::var(BUILDER_KEY_ALIAS_VAR)
                    .ok()
                    .filter(|s| !s.trim().is_empty())
            })?;
        let secret = std::env::var(BUILDER_SECRET_VAR)
            .ok()
            .filter(|s| !s.trim().is_empty())?;
        let passphrase = std::env::var(BUILDER_PASSPHRASE_VAR)
            .ok()
            .filter(|s| !s.trim().is_empty())?;
        Some(Self {
            url: url.trim().trim_end_matches('/').to_string(),
            api_key: api_key.trim().to_string(),
            secret: secret.trim().to_string(),
            passphrase: passphrase.trim().to_string(),
        })
    }
}

/// Compute Polymarket Builder HMAC-SHA256 signature (`ts + method + path + body`).
pub fn builder_hmac_signature(
    secret_b64: &str,
    timestamp: i64,
    method: &str,
    path: &str,
    body: &str,
) -> Result<String, RedemptionFailure> {
    let decoded = URL_SAFE
        .decode(secret_b64)
        .map_err(|e| manual(format!("invalid POLYMARKET_BUILDER_SECRET base64: {e}")))?;
    let mut mac = Hmac::<Sha256>::new_from_slice(&decoded)
        .map_err(|e| manual(format!("invalid POLYMARKET_BUILDER_SECRET HMAC key: {e}")))?;
    let msg = format!("{timestamp}{}{path}{body}", method.to_ascii_uppercase());
    mac.update(msg.as_bytes());
    Ok(URL_SAFE.encode(mac.finalize().into_bytes()))
}

/// Whether an Option A direct on-chain failure should automatically fall back to Option B
/// (Polymarket Builder Relayer gasless submission). Permanent contract reverts such as
/// "already redeemed" or "not resolved" never fall back.
pub fn should_fallback_to_relayer(message: &str) -> bool {
    if looks_permanent(message) {
        return false;
    }
    let m = message.to_ascii_lowercase();
    [
        "insufficient funds",
        "insufficient balance",
        "zero pol",
        "no pol",
        "gas",
        "rpc",
        "timeout",
        "connect",
        "transient",
        "does not respond as a gnosis safe",
    ]
    .iter()
    .any(|k| m.contains(k))
}

impl RedeemConfig {
    /// Classify whether this account redeems directly from its EOA or through
    /// its Polymarket Gnosis Safe proxy wallet.
    pub fn execution_mode(&self) -> RedeemExecutionMode {
        if self.holder == self.signer {
            RedeemExecutionMode::DirectEoa
        } else {
            RedeemExecutionMode::GnosisSafeProxy {
                safe: self.holder,
                owner: self.signer,
            }
        }
    }
    /// Read the configuration from the process environment. An error here is
    /// always `manual`: redemption cannot run at all (feature switched off, or
    /// no RPC endpoint), and the caller must report the claim as
    /// manual-required rather than silently leaving it un-redeemed.
    pub fn from_env(signer: Address, holder: Address) -> Result<Self, RedemptionFailure> {
        let enabled = std::env::var(REDEEM_ENABLED_VAR)
            .map(|v| {
                !matches!(
                    v.trim().to_ascii_lowercase().as_str(),
                    "0" | "false" | "off" | "no"
                )
            })
            .unwrap_or(true);
        let rpc_url = std::env::var(RPC_URL_VAR)
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        if !enabled {
            return Err(manual(format!(
                "{REDEEM_ENABLED_VAR} is off — redeem the settled claim by hand"
            )));
        }
        let Some(rpc_url) = rpc_url else {
            return Err(manual(format!(
                "{RPC_URL_VAR} is not set — no on-chain endpoint to redeem through"
            )));
        };
        Ok(Self {
            enabled,
            rpc_url: Some(rpc_url),
            holder,
            signer,
            private_key: None,
        })
    }

    pub fn with_private_key(mut self, private_key: String) -> Self {
        if !private_key.trim().is_empty() {
            self.private_key = Some(private_key);
        }
        self
    }

    fn resolve_signer(&self) -> anyhow::Result<PrivateKeySigner> {
        if let Some(pk) = self.private_key.as_deref() {
            let signer = LocalSigner::from_str(pk.trim())?.with_chain_id(Some(POLYGON));
            return Ok(signer);
        }
        signer_from_env()
    }

    /// The check that decides whether a signed transaction from this wallet can
    /// move the position at all.
    ///
    /// CTF `redeemPositions` burns the CALLER's conditional tokens. Polymarket
    /// accounts whose funder is a proxy/deposit wallet hold their positions in
    /// that contract, so an EOA call would mine a transaction that redeems
    /// nothing while looking exactly like success — the one outcome this module
    /// must never produce. Such an account has to redeem through the wallet
    /// contract; this bridge refuses instead of burning gas on a no-op.
    pub fn holder_check(&self) -> Result<(), RedemptionFailure> {
        if self.holder != self.signer {
            return Err(manual(format!(
                "positions are held by {} but the signer is {} — a direct CTF redeem \
                 cannot move them (proxy/deposit-wallet account); redeem manually",
                self.holder, self.signer
            )));
        }
        Ok(())
    }
}

fn manual(message: String) -> RedemptionFailure {
    RedemptionFailure {
        message,
        manual: true,
    }
}

fn failed(failure: RedemptionFailure) -> RedeemOutcome {
    RedeemOutcome::Failed {
        message: failure.message,
        manual: failure.manual,
    }
}

/// The deployed addresses of the venue for one kind of market, straight from the
/// SDK's chain table — never a hand-copied literal. The collateral token in
/// particular is *not* the bridged USDC.e contract a Polygon wallet usually
/// holds, so a hardcoded address there would redeem against the wrong token.
fn chain_config(neg_risk: bool) -> Result<&'static ContractConfig, RedemptionFailure> {
    contract_config(POLYGON, neg_risk).ok_or_else(|| {
        manual(format!(
            "the SDK has no Polymarket contract configuration for chain {POLYGON}"
        ))
    })
}

/// The signer used for redemption, read from the same environment variable the
/// order path uses. Kept separate from `venue.rs`'s signer because the redeem
/// path must be usable (and testable) without an authenticated CLOB client.
pub fn signer_from_env() -> anyhow::Result<PrivateKeySigner> {
    let pk = std::env::var("POLYMARKET_PRIVATE_KEY")
        .context("POLYMARKET_PRIVATE_KEY required for redemption")?;
    let signer = LocalSigner::from_str(pk.trim())?.with_chain_id(Some(POLYGON));
    Ok(signer)
}

/// Execute a single Safe `CALL` transaction through a verified 1-of-1 Gnosis Safe
/// proxy wallet owned by `owner`. Fails closed to `manual: true` before sending
/// any gas if `safe` is not a Gnosis Safe, `threshold != 1`, or `owner` is not
/// an owner of `safe`.
/// Option A (preferred): execute a call through Polymarket's Magic Link
/// `ProxyWalletFactory::proxy` (`typeCode = 1`) using the EOA `signer`'s POL for gas.
/// Verifies `derive_proxy_wallet(owner, POLYGON) == Some(proxy_wallet)` before
/// broadcasting so a misconfigured holder address can never send a doomed tx.
async fn exec_magic_proxy_call<P: Provider + Clone>(
    provider: P,
    proxy_wallet: Address,
    owner: Address,
    target: Address,
    calldata: Bytes,
) -> Result<(B256, u64), RedemptionFailure> {
    if derive_proxy_wallet(owner, POLYGON) != Some(proxy_wallet) {
        return Err(manual(format!(
            "holder {proxy_wallet} does not match derived Magic Link proxy wallet for signer {owner} — automated proxy execution refused"
        )));
    }
    let factory_addr = Address::from_str(PROXY_WALLET_FACTORY_ADDRESS)
        .map_err(|e| manual(format!("invalid ProxyWalletFactory address: {e}")))?;
    let factory = IProxyWalletFactory::new(factory_addr, provider);
    let calls = vec![IProxyWalletFactory::ProxyCall {
        typeCode: PROXY_CALL_TYPE_CALL,
        to: target,
        value: U256::ZERO,
        data: calldata,
    }];
    tracing::info!(
        proxy = %proxy_wallet,
        factory = %factory_addr,
        target = %target,
        "redeem: executing via Option A (ProxyWalletFactory::proxy)"
    );
    let pending = tokio::time::timeout(RPC_CALL_TIMEOUT, factory.proxy(calls).send())
        .await
        .map_err(|_| RedemptionFailure {
            manual: false,
            message: format!(
                "ProxyWalletFactory::proxy send timed out after {}s",
                RPC_CALL_TIMEOUT.as_secs()
            ),
        })?
        .map_err(|e| {
            let raw = e.to_string();
            RedemptionFailure {
                manual: looks_permanent(&raw),
                message: format!(
                    "ProxyWalletFactory::proxy send failed: {}",
                    classify_message(&raw)
                ),
            }
        })?;
    let receipt = tokio::time::timeout(RPC_RECEIPT_TIMEOUT, pending.get_receipt())
        .await
        .map_err(|_| RedemptionFailure {
            manual: false,
            message: format!(
                "ProxyWalletFactory::proxy receipt wait timed out after {}s",
                RPC_RECEIPT_TIMEOUT.as_secs()
            ),
        })?
        .map_err(|e| RedemptionFailure {
            manual: false,
            message: format!(
                "ProxyWalletFactory::proxy receipt wait failed: {}",
                classify_message(&e.to_string())
            ),
        })?;
    if !receipt.status() {
        return Err(RedemptionFailure {
            manual: true,
            message: format!(
                "ProxyWalletFactory::proxy {:#x} reverted on-chain",
                receipt.transaction_hash
            ),
        });
    }
    Ok((receipt.transaction_hash, receipt.block_number.unwrap_or(0)))
}

/// Build the Polymarket Relayer v2 GSN-style `rlx:` struct hash for Magic Link
/// PROXY wallets. The final 20 bytes MUST be the relayer EOA returned by
/// `GET /relay-payload` (`"address"`), matching `RelayHub.relayCall`'s `msg.sender`.
#[allow(clippy::too_many_arguments)]
fn relayer_proxy_struct_hash(
    from: Address,
    to: Address,
    data: &[u8],
    relayer_fee: U256,
    gas_price: U256,
    gas_limit: U256,
    nonce: U256,
    relay_hub: Address,
    relay: Address,
) -> B256 {
    let mut preimage = Vec::with_capacity(4 + 20 + 20 + data.len() + 32 * 4 + 20 + 20);
    preimage.extend_from_slice(b"rlx:");
    preimage.extend_from_slice(from.as_slice());
    preimage.extend_from_slice(to.as_slice());
    preimage.extend_from_slice(data);
    preimage.extend_from_slice(&relayer_fee.to_be_bytes::<32>());
    preimage.extend_from_slice(&gas_price.to_be_bytes::<32>());
    preimage.extend_from_slice(&gas_limit.to_be_bytes::<32>());
    preimage.extend_from_slice(&nonce.to_be_bytes::<32>());
    preimage.extend_from_slice(relay_hub.as_slice());
    preimage.extend_from_slice(relay.as_slice());
    keccak256(&preimage)
}

/// Build the Gnosis Safe EIP-712 `SafeTx` signing hash for gasless Builder
/// Relayer v2 `type: "SAFE"` submission on Polygon mainnet.
fn relayer_safe_tx_hash(safe: Address, to: Address, data: &[u8], nonce: U256) -> B256 {
    let domain_typehash = keccak256(b"EIP712Domain(uint256 chainId,address verifyingContract)");
    let mut domain_enc = Vec::with_capacity(96);
    domain_enc.extend_from_slice(domain_typehash.as_slice());
    domain_enc.extend_from_slice(&U256::from(POLYGON).to_be_bytes::<32>());
    let mut safe_word = [0u8; 32];
    safe_word[12..32].copy_from_slice(safe.as_slice());
    domain_enc.extend_from_slice(&safe_word);
    let domain_separator = keccak256(&domain_enc);

    let safe_tx_typehash = keccak256(
        b"SafeTx(address to,uint256 value,bytes data,uint8 operation,uint256 safeTxGas,uint256 baseGas,uint256 gasPrice,address gasToken,address refundReceiver,uint256 nonce)",
    );
    let data_hash = keccak256(data);
    let mut tx_enc = Vec::with_capacity(32 * 11);
    tx_enc.extend_from_slice(safe_tx_typehash.as_slice());
    let mut to_word = [0u8; 32];
    to_word[12..32].copy_from_slice(to.as_slice());
    tx_enc.extend_from_slice(&to_word);
    tx_enc.extend_from_slice(&U256::ZERO.to_be_bytes::<32>()); // value
    tx_enc.extend_from_slice(data_hash.as_slice()); // keccak256(data)
    tx_enc.extend_from_slice(&U256::ZERO.to_be_bytes::<32>()); // operation = CALL (0)
    tx_enc.extend_from_slice(&U256::ZERO.to_be_bytes::<32>()); // safeTxGas
    tx_enc.extend_from_slice(&U256::ZERO.to_be_bytes::<32>()); // baseGas
    tx_enc.extend_from_slice(&U256::ZERO.to_be_bytes::<32>()); // gasPrice
    tx_enc.extend_from_slice(&[0u8; 32]); // gasToken = 0x0
    tx_enc.extend_from_slice(&[0u8; 32]); // refundReceiver = 0x0
    tx_enc.extend_from_slice(&nonce.to_be_bytes::<32>());
    let struct_hash = keccak256(&tx_enc);

    let mut digest_preimage = Vec::with_capacity(2 + 32 + 32);
    digest_preimage.extend_from_slice(&[0x19, 0x01]);
    digest_preimage.extend_from_slice(domain_separator.as_slice());
    digest_preimage.extend_from_slice(struct_hash.as_slice());
    keccak256(&digest_preimage)
}

/// Option B (fallback): submit a gasless Magic Link `PROXY` or Gnosis `SAFE`
/// transaction through Polymarket Builder Relayer v2 (`GET /relay-payload`,
/// `POST /submit`, poll `GET /transaction` until mined/confirmed).
async fn exec_relayer_call<P: Provider + Clone>(
    provider: P,
    relayer: &RelayerConfig,
    signer: &PrivateKeySigner,
    proxy_wallet: Address,
    is_safe: bool,
    target: Address,
    inner_calldata: Bytes,
) -> Result<(B256, u64), RedemptionFailure> {
    let http = crate::proxy::apply_reqwest(reqwest::Client::builder())
        .map_err(|e| RedemptionFailure {
            manual: false,
            message: format!(
                "relayer HTTP proxy config failed: {}",
                classify_message(&e.to_string())
            ),
        })?
        .timeout(Duration::from_secs(20))
        .build()
        .map_err(|e| RedemptionFailure {
            manual: false,
            message: format!(
                "relayer HTTP client init failed: {}",
                classify_message(&e.to_string())
            ),
        })?;
    let from = signer.address();
    let wallet_type = if is_safe { "SAFE" } else { "PROXY" };
    if !is_safe && derive_proxy_wallet(from, POLYGON) != Some(proxy_wallet) {
        return Err(manual(format!(
            "holder {proxy_wallet} does not match derived Magic Link proxy wallet for signer {from}"
        )));
    }

    let payload_url = format!(
        "{}/relay-payload?address={from:#x}&type={wallet_type}",
        relayer.url
    );
    let payload_resp: serde_json::Value = http
        .get(&payload_url)
        .send()
        .await
        .map_err(|e| RedemptionFailure {
            manual: false,
            message: format!(
                "relayer /relay-payload request failed: {}",
                classify_message(&e.to_string())
            ),
        })?
        .error_for_status()
        .map_err(|e| RedemptionFailure {
            manual: false,
            message: format!(
                "relayer /relay-payload HTTP error: {}",
                classify_message(&e.to_string())
            ),
        })?
        .json()
        .await
        .map_err(|e| RedemptionFailure {
            manual: false,
            message: format!(
                "relayer /relay-payload JSON parse failed: {}",
                classify_message(&e.to_string())
            ),
        })?;
    let nonce_str = payload_resp
        .get("nonce")
        .and_then(|v| {
            v.as_str()
                .map(str::to_string)
                .or_else(|| v.as_u64().map(|n| n.to_string()))
        })
        .ok_or_else(|| RedemptionFailure {
            manual: false,
            message: format!("relayer /relay-payload missing nonce: {payload_resp}"),
        })?;
    let nonce = U256::from_str(&nonce_str).map_err(|e| RedemptionFailure {
        manual: false,
        message: format!("relayer nonce parse failed ({nonce_str}): {e}"),
    })?;

    let body = if is_safe {
        let safe_tx_hash =
            relayer_safe_tx_hash(proxy_wallet, target, inner_calldata.as_ref(), nonce);
        // Polymarket Builder Relayer SAFE signatures use personal_sign (eth_sign)
        // over safeTxHash with Safe's `v = 31 | 32` (+4 offset).
        let raw_sig = signer
            .sign_message(safe_tx_hash.as_slice())
            .await
            .map_err(|e| manual(format!("relayer safe signature failed: {e}")))?;
        let mut sig_bytes = raw_sig.as_bytes();
        let v = sig_bytes[64];
        sig_bytes[64] = match v {
            0 | 1 => v + 31,
            27 | 28 => v + 4,
            other => other,
        };
        let sig_hex = format!("0x{}", alloy::hex::encode(sig_bytes));
        serde_json::json!({
            "from": format!("{from:#x}"),
            "to": format!("{target:#x}"),
            "proxyWallet": format!("{proxy_wallet:#x}"),
            "data": format!("{inner_calldata:#x}"),
            "nonce": nonce_str,
            "signature": sig_hex,
            "signatureParams": {
                "gasPrice": "0",
                "operation": "0",
                "safeTxnGas": "0",
                "baseGas": "0",
                "gasToken": format!("{:#x}", Address::ZERO),
                "refundReceiver": format!("{:#x}", Address::ZERO),
            },
            "type": "SAFE",
        })
    } else {
        let relay_str = payload_resp
            .get("address")
            .and_then(|v| v.as_str())
            .ok_or_else(|| RedemptionFailure {
                manual: false,
                message: format!("relayer /relay-payload missing relay address: {payload_resp}"),
            })?;
        let relay_eoa = Address::from_str(relay_str.trim()).map_err(|e| RedemptionFailure {
            manual: false,
            message: format!("relayer /relay-payload invalid relay address ({relay_str}): {e}"),
        })?;
        let factory_addr = Address::from_str(PROXY_WALLET_FACTORY_ADDRESS)
            .map_err(|e| manual(format!("invalid ProxyWalletFactory address: {e}")))?;
        let relay_hub = Address::from_str(POLYGON_RELAY_HUB)
            .map_err(|e| manual(format!("invalid Polygon RelayHub address: {e}")))?;
        let proxy_calldata = encode_magic_proxy_calldata(target, inner_calldata);
        let gas_limit = U256::from(500_000u64);
        let struct_hash = relayer_proxy_struct_hash(
            from,
            factory_addr,
            proxy_calldata.as_ref(),
            U256::ZERO,
            U256::ZERO,
            gas_limit,
            nonce,
            relay_hub,
            relay_eoa,
        );
        let sig = signer
            .sign_message(struct_hash.as_slice())
            .await
            .map_err(|e| manual(format!("relayer proxy signature failed: {e}")))?;
        serde_json::json!({
            "from": format!("{from:#x}"),
            "to": format!("{factory_addr:#x}"),
            "proxyWallet": format!("{proxy_wallet:#x}"),
            "data": format!("{proxy_calldata:#x}"),
            "nonce": nonce_str,
            "signature": format!("{sig}"),
            "signatureParams": {
                "gasPrice": "0",
                "gasLimit": gas_limit.to_string(),
                "relayerFee": "0",
                "relayHub": format!("{relay_hub:#x}"),
                "relay": format!("{relay_eoa:#x}"),
                "nonce": nonce_str,
            },
            "type": "PROXY",
        })
    };

    let submit_path = "/submit";
    let body_str = serde_json::to_string(&body)
        .map_err(|e| manual(format!("relayer JSON encode failed: {e}")))?;
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64;
    let builder_sig = builder_hmac_signature(&relayer.secret, ts, "POST", submit_path, &body_str)?;

    tracing::info!(
        proxy = %proxy_wallet,
        wallet_type,
        target = %target,
        nonce = %nonce_str,
        "redeem/merge: executing via Option B (Polymarket Builder Relayer v2)"
    );
    let submit_resp: serde_json::Value = http
        .post(format!("{}{submit_path}", relayer.url))
        .header("Content-Type", "application/json")
        .header("POLY_BUILDER_API_KEY", &relayer.api_key)
        .header("POLY_BUILDER_SIGNATURE", &builder_sig)
        .header("POLY_BUILDER_TIMESTAMP", ts.to_string())
        .header("POLY_BUILDER_PASSPHRASE", &relayer.passphrase)
        .body(body_str)
        .send()
        .await
        .map_err(|e| RedemptionFailure {
            manual: false,
            message: format!(
                "relayer /submit request failed: {}",
                classify_message(&e.to_string())
            ),
        })?
        .error_for_status()
        .map_err(|e| RedemptionFailure {
            manual: false,
            message: format!(
                "relayer /submit HTTP error: {}",
                classify_message(&e.to_string())
            ),
        })?
        .json()
        .await
        .map_err(|e| RedemptionFailure {
            manual: false,
            message: format!(
                "relayer /submit JSON parse failed: {}",
                classify_message(&e.to_string())
            ),
        })?;

    let mut tx_hash_opt = submit_resp
        .get("transactionHash")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let tx_id = submit_resp
        .get("transactionID")
        .and_then(|v| v.as_str())
        .unwrap_or("");

    // Always poll `/transaction?id={tx_id}` until terminal state (`STATE_MINED`
    // / `STATE_CONFIRMED` / `STATE_FAILED` / `STATE_INVALID`) even if `/submit`
    // returned an early unmined `transactionHash`, avoiding premature receipt
    // failures and duplicate relayer submissions.
    if !tx_id.is_empty() {
        for _ in 0..RELAYER_POLL_ATTEMPTS {
            tokio::time::sleep(Duration::from_millis(RELAYER_POLL_INTERVAL_MS)).await;
            let poll_url = format!("{}/transaction?id={tx_id}", relayer.url);
            let Ok(resp) = http.get(&poll_url).send().await else {
                continue;
            };
            let Ok(json) = resp.json::<serde_json::Value>().await else {
                continue;
            };
            let entry = json.as_array().and_then(|a| a.first()).unwrap_or(&json);
            let state = entry.get("state").and_then(|v| v.as_str()).unwrap_or("");
            if let Some(h) = entry
                .get("transactionHash")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
            {
                tx_hash_opt = Some(h.to_string());
            }
            if matches!(state, "STATE_MINED" | "STATE_CONFIRMED") && tx_hash_opt.is_some() {
                break;
            }
            if matches!(state, "STATE_FAILED" | "STATE_INVALID") {
                return Err(RedemptionFailure {
                    manual: true,
                    message: format!("relayer transaction {tx_id} ended in {state}: {entry}"),
                });
            }
        }
    }

    let tx_hash_str = tx_hash_opt.ok_or_else(|| RedemptionFailure {
        manual: false,
        message: format!("relayer submission {tx_id} did not return a transactionHash yet"),
    })?;
    let tx_hash = B256::from_str(tx_hash_str.trim()).map_err(|e| RedemptionFailure {
        manual: false,
        message: format!("relayer returned invalid transactionHash ({tx_hash_str}): {e}"),
    })?;
    let receipt = tokio::time::timeout(RPC_CALL_TIMEOUT, provider.get_transaction_receipt(tx_hash))
        .await
        .map_err(|_| RedemptionFailure {
            manual: false,
            message: format!("relayer receipt fetch timed out for {tx_hash:#x}"),
        })?
        .map_err(|e| RedemptionFailure {
            manual: false,
            message: format!(
                "relayer receipt fetch failed for {tx_hash:#x}: {}",
                classify_message(&e.to_string())
            ),
        })?
        .ok_or_else(|| RedemptionFailure {
            manual: false,
            message: format!("relayer transaction {tx_hash:#x} receipt not available yet"),
        })?;
    if !receipt.status() {
        return Err(RedemptionFailure {
            manual: true,
            message: format!("relayer transaction {tx_hash:#x} reverted on-chain"),
        });
    }
    Ok((tx_hash, receipt.block_number.unwrap_or(0)))
}

/// Result of Option A proxy execution, reporting whether `safe` was verified as
/// a Gnosis Safe (`true`) or fell back to Magic Link Proxy (`false`) so Option
/// B relayer fallback dispatches the matching `SAFE` vs `PROXY` payload.
async fn exec_safe_1of1_call<P: Provider + Clone>(
    provider: P,
    safe: Address,
    owner: Address,
    target: Address,
    calldata: Bytes,
) -> Result<(B256, u64), (RedemptionFailure, bool)> {
    let safe_contract = IGnosisSafe::new(safe, provider.clone());
    let threshold = match tokio::time::timeout(
        RPC_CALL_TIMEOUT,
        safe_contract.getThreshold().call(),
    )
    .await
    {
        Ok(Ok(t)) => t,
        Ok(Err(e)) => {
            let raw = e.to_string();
            let lower = raw.to_ascii_lowercase();
            let is_non_safe = lower.contains("revert") || lower.contains("empty");
            if is_non_safe {
                // Magic Link proxy wallets do not expose Gnosis Safe `getThreshold()`;
                // proceed via Option A (direct `ProxyWalletFactory::proxy`).
                return exec_magic_proxy_call(provider, safe, owner, target, calldata)
                    .await
                    .map_err(|err| (err, false));
            }
            return Err((
                RedemptionFailure {
                    manual: false,
                    message: format!(
                        "holder {safe} does not respond as a Gnosis Safe (getThreshold failed: {}); transient RPC error — will retry",
                        classify_message(&raw),
                    ),
                },
                false,
            ));
        }
        Err(_) => {
            return Err((
                RedemptionFailure {
                    manual: false,
                    message: format!(
                        "holder {safe} Gnosis Safe getThreshold timed out after {}s",
                        RPC_CALL_TIMEOUT.as_secs()
                    ),
                },
                false,
            ));
        }
    };
    if threshold != U256::from(1u8) {
        return Err((
            manual(format!(
                "Gnosis Safe {safe} requires {threshold} signatures (multi-sig); automated 1-of-1 execution is refused — redeem manually"
            )),
            true,
        ));
    }
    let is_owner =
        match tokio::time::timeout(RPC_CALL_TIMEOUT, safe_contract.isOwner(owner).call()).await {
            Ok(Ok(v)) => v,
            Ok(Err(e)) => {
                return Err((
                    RedemptionFailure {
                        manual: false,
                        message: format!(
                            "Gnosis Safe isOwner check failed: {}",
                            classify_message(&e.to_string())
                        ),
                    },
                    true,
                ));
            }
            Err(_) => {
                return Err((
                    RedemptionFailure {
                        manual: false,
                        message: format!(
                            "Gnosis Safe isOwner check timed out after {}s",
                            RPC_CALL_TIMEOUT.as_secs()
                        ),
                    },
                    true,
                ));
            }
        };
    if !is_owner {
        return Err((
            manual(format!(
                "signer {owner} is not an owner of Gnosis Safe {safe} — cannot execute automated redemption"
            )),
            true,
        ));
    }

    let sig = encode_safe_prevalidated_signature(owner);
    let pending = tokio::time::timeout(
        RPC_CALL_TIMEOUT,
        safe_contract
            .execTransaction(
                target,
                U256::ZERO,
                calldata,
                0u8,
                U256::ZERO,
                U256::ZERO,
                U256::ZERO,
                Address::ZERO,
                Address::ZERO,
                sig,
            )
            .send(),
    )
    .await
    .map_err(|_| {
        (
            RedemptionFailure {
                manual: false,
                message: format!(
                    "Safe execTransaction send timed out after {}s",
                    RPC_CALL_TIMEOUT.as_secs()
                ),
            },
            true,
        )
    })?
    .map_err(|e| {
        let raw = e.to_string();
        (
            RedemptionFailure {
                manual: looks_permanent(&raw),
                message: format!(
                    "Safe execTransaction send failed: {}",
                    classify_message(&raw)
                ),
            },
            true,
        )
    })?;
    let receipt = tokio::time::timeout(RPC_RECEIPT_TIMEOUT, pending.get_receipt())
        .await
        .map_err(|_| {
            (
                RedemptionFailure {
                    manual: false,
                    message: format!(
                        "Safe execTransaction receipt wait timed out after {}s",
                        RPC_RECEIPT_TIMEOUT.as_secs()
                    ),
                },
                true,
            )
        })?
        .map_err(|e| {
            (
                RedemptionFailure {
                    manual: false,
                    message: format!(
                        "Safe execTransaction receipt wait failed: {}",
                        classify_message(&e.to_string())
                    ),
                },
                true,
            )
        })?;
    if !receipt.status() {
        return Err((
            RedemptionFailure {
                manual: true,
                message: format!(
                    "Safe execTransaction {:#x} reverted on-chain",
                    receipt.transaction_hash
                ),
            },
            true,
        ));
    }
    Ok((receipt.transaction_hash, receipt.block_number.unwrap_or(0)))
}

/// Redeem one settled claim on-chain.
///
/// Branches cleanly by wallet architecture and market type:
/// - Direct EOA (`holder == signer`): direct CTF / NegRisk call via SDK client.
/// - Polymarket 1-of-1 Gnosis Safe proxy (`holder != signer`): pre-flight
///   verifies `getThreshold() == 1` and `isOwner(signer) == true`, then
///   executes the exact CTF / NegRisk calldata through `Safe.execTransaction`.
///
/// Both verify the receipt's collateral `Transfer` logs paid to `config.holder`.
#[allow(clippy::too_many_lines)] // one linear chain: validate → sign → send → verify
pub async fn redeem_claim(config: &RedeemConfig, request: &RedemptionRequest) -> RedeemOutcome {
    let mode = config.execution_mode();
    let Some(rpc_url) = config.rpc_url.as_deref() else {
        return failed(manual(format!("{RPC_URL_VAR} is not set")));
    };
    let signer = match config.resolve_signer() {
        Ok(s) => s,
        Err(e) => return failed(manual(format!("redeem signer unavailable: {e}"))),
    };
    let condition_id = match B256::from_str(request.condition_id.trim()) {
        Ok(c) => c,
        Err(e) => {
            return failed(manual(format!(
                "condition id {} is not a bytes32: {e}",
                request.condition_id
            )));
        }
    };
    let chain = match chain_config(request.neg_risk) {
        Ok(c) => c,
        Err(f) => return failed(f),
    };
    if request.neg_risk && chain.neg_risk_adapter.is_none() {
        return failed(manual(format!(
            "neg-risk claim but the SDK has no NegRisk adapter for chain {POLYGON}"
        )));
    }
    if request.outcome_shares.is_empty() {
        return failed(manual(
            "claim carries no outcome shares to redeem".to_string(),
        ));
    }

    let provider = match tokio::time::timeout(
        RPC_CONNECT_TIMEOUT,
        ProviderBuilder::new()
            .wallet(signer.clone())
            .connect(rpc_url),
    )
    .await
    {
        Ok(Ok(p)) => p,
        Ok(Err(e)) => {
            return failed(RedemptionFailure {
                message: format!("RPC connect failed: {}", classify_message(&e.to_string())),
                manual: false,
            });
        }
        Err(_) => {
            return failed(RedemptionFailure {
                message: format!(
                    "RPC connect timed out after {}s",
                    RPC_CONNECT_TIMEOUT.as_secs()
                ),
                manual: false,
            });
        }
    };
    let client = match CtfClient::with_neg_risk(provider, POLYGON) {
        Ok(c) => c,
        Err(e) => {
            return failed(manual(format!(
                "CTF client init failed: {}",
                classify_message(&e.to_string())
            )));
        }
    };

    let mut neg_risk_amounts: Vec<U256> = request
        .outcome_shares
        .iter()
        .map(|s| decimal_to_base_units(*s))
        .collect();
    if request.neg_risk {
        let adapter = match chain.neg_risk_adapter {
            Some(a) => a,
            None => return failed(manual("NegRisk adapter missing".to_string())),
        };
        let positions = IERC1155Positions::new(chain.conditional_tokens, client.provider().clone());
        match tokio::time::timeout(
            RPC_CALL_TIMEOUT,
            positions.isApprovedForAll(config.holder, adapter).call(),
        )
        .await
        {
            Ok(Ok(true)) => {}
            Ok(Ok(false)) => {
                return failed(manual(format!(
                    "the NegRisk adapter {adapter} is not approved to move position tokens held by \
                     {} — call setApprovalForAll({adapter}, true) on {} from that address once, \
                     then this retries on its own",
                    config.holder, chain.conditional_tokens
                )));
            }
            Ok(Err(e)) => {
                return failed(RedemptionFailure {
                    message: format!(
                        "NegRisk approval check failed: {}",
                        classify_message(&e.to_string())
                    ),
                    manual: false,
                });
            }
            Err(_) => {
                return failed(RedemptionFailure {
                    message: format!(
                        "NegRisk approval check timed out after {}s",
                        RPC_CALL_TIMEOUT.as_secs()
                    ),
                    manual: false,
                });
            }
        }
        // Clamp NegRisk outcome amounts to the holder's actual on-chain
        // ERC-1155 balances so a 1-micro-share fee/rounding deficit never
        // triggers a permanent `ERC1155: insufficient balance` revert.
        for (idx, amt) in neg_risk_amounts.iter_mut().enumerate() {
            if amt.is_zero() || idx >= 2 {
                continue;
            }
            let index_set = U256::from(1u64 << idx);
            if let Ok(Ok(col_id)) = tokio::time::timeout(
                RPC_CALL_TIMEOUT,
                positions
                    .getCollectionId(B256::ZERO, condition_id, index_set)
                    .call(),
            )
            .await
                && let Ok(Ok(pos_id)) = tokio::time::timeout(
                    RPC_CALL_TIMEOUT,
                    positions.getPositionId(chain.collateral, col_id).call(),
                )
                .await
                && let Ok(Ok(onchain_bal)) = tokio::time::timeout(
                    RPC_CALL_TIMEOUT,
                    positions.balanceOf(config.holder, pos_id).call(),
                )
                .await
                && onchain_bal < *amt
            {
                tracing::warn!(
                    claim = %request.id,
                    outcome_idx = idx,
                    ledger_units = %*amt,
                    onchain_units = %onchain_bal,
                    "redeem: clamping NegRisk redeem amount to on-chain ERC-1155 balance"
                );
                *amt = onchain_bal;
            }
        }
    }

    tracing::info!(
        claim = %request.id,
        condition_id = %request.condition_id,
        neg_risk = request.neg_risk,
        expected = %request.expected_payout_usd,
        mode = ?mode,
        "redeem: sending on-chain redemption"
    );

    let (tx_hash, block_number) = match mode {
        RedeemExecutionMode::DirectEoa => {
            let sent = if request.neg_risk {
                let req = RedeemNegRiskRequest::builder()
                    .condition_id(condition_id)
                    .amounts(neg_risk_amounts.clone())
                    .build();
                tokio::time::timeout(RPC_RECEIPT_TIMEOUT, client.redeem_neg_risk(&req))
                    .await
                    .map_err(|_| {
                        format!(
                            "redeem_neg_risk timed out after {}s",
                            RPC_RECEIPT_TIMEOUT.as_secs()
                        )
                    })
                    .and_then(|r| {
                        r.map(|v| (v.transaction_hash, v.block_number))
                            .map_err(|e| e.to_string())
                    })
            } else {
                let req = RedeemPositionsRequest::for_binary_market(chain.collateral, condition_id);
                tokio::time::timeout(RPC_RECEIPT_TIMEOUT, client.redeem_positions(&req))
                    .await
                    .map_err(|_| {
                        format!(
                            "redeem_positions timed out after {}s",
                            RPC_RECEIPT_TIMEOUT.as_secs()
                        )
                    })
                    .and_then(|r| {
                        r.map(|v| (v.transaction_hash, v.block_number))
                            .map_err(|e| e.to_string())
                    })
            };
            match sent {
                Ok(v) => v,
                Err(raw) => {
                    return failed(RedemptionFailure {
                        manual: looks_permanent(&raw),
                        message: classify_message(&raw),
                    });
                }
            }
        }
        RedeemExecutionMode::GnosisSafeProxy { safe, owner } => {
            let (target, calldata) = if request.neg_risk {
                let adapter = chain.neg_risk_adapter.expect("checked above");
                (
                    adapter,
                    encode_negrisk_redeem_calldata(condition_id, neg_risk_amounts.clone()),
                )
            } else {
                (
                    chain.conditional_tokens,
                    encode_ctf_redeem_calldata(chain.collateral, condition_id),
                )
            };
            match exec_safe_1of1_call(
                client.provider().clone(),
                safe,
                owner,
                target,
                calldata.clone(),
            )
            .await
            {
                Ok(v) => v,
                Err((primary_err, is_safe)) => {
                    if should_fallback_to_relayer(&primary_err.message) {
                        if let Some(relayer) = RelayerConfig::from_env() {
                            tracing::warn!(
                                claim = %request.id,
                                proxy = %safe,
                                is_safe,
                                error = %primary_err.message,
                                "redeem: Option A failed; falling back to Option B (Builder Relayer v2)"
                            );
                            match exec_relayer_call(
                                client.provider().clone(),
                                &relayer,
                                &signer,
                                safe,
                                is_safe,
                                target,
                                calldata,
                            )
                            .await
                            {
                                Ok(v) => v,
                                Err(relayer_err) => {
                                    return failed(RedemptionFailure {
                                        manual: primary_err.manual && relayer_err.manual,
                                        message: format!(
                                            "Option A failed ({}) and Option B relayer fallback failed ({})",
                                            primary_err.message, relayer_err.message
                                        ),
                                    });
                                }
                            }
                        } else {
                            return failed(RedemptionFailure {
                                manual: primary_err.manual,
                                message: format!(
                                    "{} (Option B gasless fallback inactive: set {BUILDER_API_KEY_VAR}, {BUILDER_SECRET_VAR}, {BUILDER_PASSPHRASE_VAR} or fund signer with POL)",
                                    primary_err.message
                                ),
                            });
                        }
                    } else {
                        return failed(primary_err);
                    }
                }
            }
        }
    };

    // "Mined" is not "paid": read the receipt back and count what the collateral
    // actually moved to the holder. A redeem that mines but transfers nothing
    // must never be reported as cash.
    let receipt = match tokio::time::timeout(
        RPC_CALL_TIMEOUT,
        client.provider().get_transaction_receipt(tx_hash),
    )
    .await
    {
        Ok(Ok(Some(r))) => r,
        Ok(Ok(None)) => {
            return failed(RedemptionFailure {
                message: format!(
                    "redeem transaction {tx_hash:#x} was sent but its receipt is not available yet \
                     — reporting it unredeemed"
                ),
                manual: false,
            });
        }
        Ok(Err(e)) => {
            return failed(RedemptionFailure {
                message: format!(
                    "receipt fetch failed for {tx_hash:#x}: {}",
                    classify_message(&e.to_string())
                ),
                manual: false,
            });
        }
        Err(_) => {
            return failed(RedemptionFailure {
                message: format!(
                    "receipt fetch timed out for {tx_hash:#x} after {}s",
                    RPC_CALL_TIMEOUT.as_secs()
                ),
                manual: false,
            });
        }
    };
    let paid = paid_to_holder(receipt.logs(), chain.collateral, config.holder);
    let expected = request.expected_payout_usd;
    if expected > Decimal::ZERO && paid < expected - PAYOUT_TOLERANCE_USD {
        return failed(manual(format!(
            "redeem transaction {tx_hash:#x} mined in block {block_number:?} but the collateral \
             transfer to {} was {paid} USDC, not the {expected} the settlement booked — the claim \
             is left unredeemed; check it by hand before the cash is assumed",
            config.holder
        )));
    }

    tracing::info!(
        claim = %request.id,
        tx = %format!("{tx_hash:#x}"),
        block = block_number,
        paid = %paid,
        "redeem: confirmed on-chain"
    );
    RedeemOutcome::Confirmed {
        tx_hash: format!("{tx_hash:#x}"),
        block_number: Some(block_number),
        paid_usd: paid,
    }
}

/// Pure: the collateral a mined redeem transaction actually paid `holder`, summed
/// from the receipt's collateral `Transfer` logs.
///
/// A no-op redeem (the transaction mined but the CTF burned nothing of the
/// caller's) sums to zero — exactly the case the caller must never report as
/// success, and the reason this is read from the logs instead of from a wallet
/// balance that the trading loop is also moving.
pub fn paid_to_holder(logs: &[Log], collateral: Address, holder: Address) -> Decimal {
    logs.iter()
        .filter(|l| l.address() == collateral)
        .filter_map(|l| l.log_decode::<Transfer>().ok())
        .filter(|t| t.inner.data.to == holder)
        .fold(Decimal::ZERO, |acc, t| {
            acc + base_units_to_decimal(t.inner.data.value)
        })
}

/// Pure: does this error text describe a condition retrying cannot fix?
/// "condition not resolved", "already redeemed", "nothing to redeem" are
/// terminal; transport/gas/nonce problems are not.
pub fn looks_permanent(message: &str) -> bool {
    let m = message.to_ascii_lowercase();
    const TERMINAL: [&str; 8] = [
        "not resolved",
        "not yet resolved",
        "unresolved",
        "already redeemed",
        "payout denominator",
        "invalid condition",
        // Match ERC-1155 token-balance reverts specifically (never bare
        // "insufficient balance", which Polygon RPCs return for 0-POL gas
        // errors and would otherwise block Option B relayer fallback).
        "erc1155: insufficient balance",
        "erc1155insufficientbalance",
    ];
    TERMINAL.iter().any(|t| m.contains(t))
}

/// Trim and redact embedded URL userinfo, path keys, and query secrets from
/// RPC/HTTP errors so `POLYGON_RPC_URL` credentials never leak into logs,
/// SQLite, UI, or alerts.
fn classify_message(raw: &str) -> String {
    let base = blitzkrieg_bk_contract::net::redact_secrets(raw.trim());
    let mut rest = base.as_str();
    let mut redacted = String::with_capacity(base.len());
    while let Some(idx) = rest.find("://") {
        redacted.push_str(&rest[..idx + 3]);
        rest = &rest[idx + 3..];
        let auth_end = rest
            .find(|c: char| {
                c.is_whitespace()
                    || matches!(
                        c,
                        '/' | '?' | '#' | ')' | ']' | '"' | '\'' | ',' | ';' | '>'
                    )
            })
            .unwrap_or(rest.len());
        redacted.push_str(&rest[..auth_end]);
        rest = &rest[auth_end..];
        if rest.starts_with('/') || rest.starts_with('?') || rest.starts_with('#') {
            let tail_end = rest
                .find(|c: char| {
                    c.is_whitespace() || matches!(c, ')' | ']' | '"' | '\'' | ',' | ';' | '>')
                })
                .unwrap_or(rest.len());
            redacted.push_str("/<redacted>");
            rest = &rest[tail_end..];
        }
    }
    redacted.push_str(rest);
    let end = redacted
        .char_indices()
        .take_while(|(i, _)| *i < 400)
        .last()
        .map(|(i, c)| i + c.len_utf8())
        .unwrap_or(redacted.len());
    redacted[..end].to_string()
}

/// Shares (6-decimal fixed point) → the base units the CTF/NegRisk contracts
/// take. Pure and saturating: a negative or absurd value cannot wrap.
pub fn decimal_to_base_units(shares: Decimal) -> U256 {
    if shares <= Decimal::ZERO {
        return U256::ZERO;
    }
    let scaled = shares * Decimal::from(1_000_000u64);
    let s = scaled.trunc().to_string();
    U256::from_str(&s).unwrap_or(U256::ZERO)
}

/// Collateral base units → USDC. Pure; a value too large for `Decimal` reads as
/// zero, which can only ever make a redemption look unpaid (never paid).
pub fn base_units_to_decimal(units: U256) -> Decimal {
    Decimal::from_str(&units.to_string()).unwrap_or_default() / Decimal::from(1_000_000u64)
}

/// #461: merge one condition's complete UP+DOWN share-pairs back into collateral.
///
/// Same signing/broadcast/receipt shape as `redeem_claim`: the transaction is
/// signed locally, sent through the configured RPC endpoint, and a receipt is
/// awaited before reporting success. The CTF's `mergePositions` mints exactly
/// `amount` USDC for `amount` burned pairs, so the confirmation the core books
/// carries the amount the REQUEST declared — verified against the collateral
/// `Transfer` logs the same way a redeem is.
pub async fn merge_pairs(
    config: &RedeemConfig,
    request: &blitzkrieg_bk_contract::MergeRequest,
) -> Result<MergeReceipt, RedemptionFailure> {
    let fail = |manual: bool, message: String| Err(RedemptionFailure { manual, message });
    let mode = config.execution_mode();
    let Some(rpc_url) = config.rpc_url.as_deref() else {
        return fail(false, format!("{RPC_URL_VAR} is not set"));
    };
    let signer = match config.resolve_signer() {
        Ok(s) => s,
        Err(e) => return fail(true, format!("merge signer unavailable: {e}")),
    };
    let condition_id = match B256::from_str(request.condition_id.trim()) {
        Ok(c) => c,
        Err(e) => {
            return fail(
                true,
                format!(
                    "condition id {} is not a bytes32: {e}",
                    request.condition_id
                ),
            );
        }
    };
    if request.neg_risk {
        return fail(
            true,
            format!(
                "neg-risk merge is not automated — merge condition {} by hand through the NegRisk adapter",
                request.condition_id
            ),
        );
    }
    let chain = chain_config(false)?;

    let provider = match tokio::time::timeout(
        RPC_CONNECT_TIMEOUT,
        ProviderBuilder::new()
            .wallet(signer.clone())
            .connect(rpc_url),
    )
    .await
    {
        Ok(Ok(p)) => p,
        Ok(Err(e)) => {
            return fail(
                false,
                format!("RPC connect failed: {}", classify_message(&e.to_string())),
            );
        }
        Err(_) => {
            return fail(
                false,
                format!(
                    "RPC connect timed out after {}s",
                    RPC_CONNECT_TIMEOUT.as_secs()
                ),
            );
        }
    };
    let client = match CtfClient::with_neg_risk(provider, POLYGON) {
        Ok(c) => c,
        Err(e) => {
            return fail(
                true,
                format!(
                    "CTF client init failed: {}",
                    classify_message(&e.to_string())
                ),
            );
        }
    };
    let amount = decimal_to_base_units(request.pairs_usd);
    if amount.is_zero() {
        return fail(true, "merge request carries no complete pairs".to_string());
    }
    tracing::info!(
        claim = %request.id,
        condition_id = %request.condition_id,
        pairs = %request.pairs_usd,
        mode = ?mode,
        "merge: sending on-chain merge"
    );
    let (tx_hash, block_number) = match mode {
        RedeemExecutionMode::DirectEoa => {
            let req = polymarket_client_sdk_v2::ctf::types::MergePositionsRequest::builder()
                .collateral_token(chain.collateral)
                .condition_id(condition_id)
                .partition(vec![U256::from(1u8), U256::from(2u8)])
                .amount(amount)
                .build();
            match tokio::time::timeout(RPC_RECEIPT_TIMEOUT, client.merge_positions(&req)).await {
                Ok(Ok(r)) => (r.transaction_hash, r.block_number),
                Ok(Err(e)) => {
                    let raw = e.to_string();
                    return fail(looks_permanent(&raw), classify_message(&raw));
                }
                Err(_) => {
                    return fail(
                        false,
                        format!(
                            "merge_positions timed out after {}s",
                            RPC_RECEIPT_TIMEOUT.as_secs()
                        ),
                    );
                }
            }
        }
        RedeemExecutionMode::GnosisSafeProxy { safe, owner } => {
            let calldata = encode_ctf_merge_calldata(chain.collateral, condition_id, amount);
            match exec_safe_1of1_call(
                client.provider().clone(),
                safe,
                owner,
                chain.conditional_tokens,
                calldata.clone(),
            )
            .await
            {
                Ok(v) => v,
                Err((primary_err, is_safe)) => {
                    if should_fallback_to_relayer(&primary_err.message) {
                        if let Some(relayer) = RelayerConfig::from_env() {
                            tracing::warn!(
                                claim = %request.id,
                                proxy = %safe,
                                is_safe,
                                error = %primary_err.message,
                                "merge: Option A failed; falling back to Option B (Builder Relayer v2)"
                            );
                            match exec_relayer_call(
                                client.provider().clone(),
                                &relayer,
                                &signer,
                                safe,
                                is_safe,
                                chain.conditional_tokens,
                                calldata,
                            )
                            .await
                            {
                                Ok(v) => v,
                                Err(relayer_err) => {
                                    return Err(RedemptionFailure {
                                        manual: primary_err.manual && relayer_err.manual,
                                        message: format!(
                                            "Option A merge failed ({}) and Option B relayer fallback failed ({})",
                                            primary_err.message, relayer_err.message
                                        ),
                                    });
                                }
                            }
                        } else {
                            return Err(RedemptionFailure {
                                manual: primary_err.manual,
                                message: format!(
                                    "{} (Option B gasless fallback inactive: set {BUILDER_API_KEY_VAR}, {BUILDER_SECRET_VAR}, {BUILDER_PASSPHRASE_VAR} or fund signer with POL)",
                                    primary_err.message
                                ),
                            });
                        }
                    } else {
                        return Err(primary_err);
                    }
                }
            }
        }
    };

    // Verify the mined merge transaction actually transferred collateral to
    // `config.holder` before returning Ok so core never credits phantom USDC.
    let receipt = match tokio::time::timeout(
        RPC_CALL_TIMEOUT,
        client.provider().get_transaction_receipt(tx_hash),
    )
    .await
    {
        Ok(Ok(Some(r))) => r,
        Ok(Ok(None)) => {
            return fail(
                false,
                format!("merge transaction {tx_hash:#x} receipt not available yet"),
            );
        }
        Ok(Err(e)) => {
            return fail(
                false,
                format!(
                    "merge receipt fetch failed for {tx_hash:#x}: {}",
                    classify_message(&e.to_string())
                ),
            );
        }
        Err(_) => {
            return fail(
                false,
                format!(
                    "merge receipt fetch timed out for {tx_hash:#x} after {}s",
                    RPC_CALL_TIMEOUT.as_secs()
                ),
            );
        }
    };
    let paid = paid_to_holder(receipt.logs(), chain.collateral, config.holder);
    if request.pairs_usd > Decimal::ZERO && paid < request.pairs_usd - PAYOUT_TOLERANCE_USD {
        return fail(
            true,
            format!(
                "merge transaction {tx_hash:#x} mined in block {block_number} but collateral \
                 transfer to {} was {paid} USDC, expected {} USDC — refusing to credit phantom cash",
                config.holder, request.pairs_usd
            ),
        );
    }

    tracing::info!(
        claim = %request.id,
        tx = %format!("{tx_hash:#x}"),
        block = block_number,
        paid = %paid,
        "merge: confirmed on-chain with verified collateral transfer"
    );
    Ok(MergeReceipt {
        tx_hash: format!("{tx_hash:#x}"),
        block_number: Some(block_number),
    })
}

/// What a mined merge produced — the receipt the core books against.
pub struct MergeReceipt {
    pub tx_hash: String,
    pub block_number: Option<u64>,
}

/// Report a merge outcome back to the host in the boundary shape.
pub fn merge_to_result(
    request: &blitzkrieg_bk_contract::MergeRequest,
    outcome: Result<MergeReceipt, RedemptionFailure>,
    now_ms: i64,
) -> blitzkrieg_bk_contract::MergeResult {
    match outcome {
        Ok(r) => blitzkrieg_bk_contract::MergeResult {
            id: request.id.clone(),
            condition_id: request.condition_id.clone(),
            tx_hash: Some(r.tx_hash),
            block_number: r.block_number,
            failure: None,
            at_ms: now_ms,
        },
        Err(f) => blitzkrieg_bk_contract::MergeResult {
            id: request.id.clone(),
            condition_id: request.condition_id.clone(),
            tx_hash: None,
            block_number: None,
            failure: Some(f),
            at_ms: now_ms,
        },
    }
}

/// Report a `RedeemOutcome` back to the host in the boundary shape.
pub fn to_result(
    request: &RedemptionRequest,
    outcome: RedeemOutcome,
    now_ms: i64,
) -> RedemptionResult {
    match outcome {
        RedeemOutcome::Confirmed {
            tx_hash,
            block_number,
            ..
        } => RedemptionResult {
            id: request.id.clone(),
            condition_id: request.condition_id.clone(),
            tx_hash: Some(tx_hash),
            block_number,
            failure: None,
            at_ms: now_ms,
        },
        RedeemOutcome::Failed { message, manual } => RedemptionResult {
            id: request.id.clone(),
            condition_id: request.condition_id.clone(),
            tx_hash: None,
            block_number: None,
            failure: Some(RedemptionFailure { message, manual }),
            at_ms: now_ms,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloy::sol_types::SolEvent as _;
    use rust_decimal_macros::dec;

    /// A receipt log as the RPC returns it, for an ERC-20 `Transfer`.
    fn transfer_log(collateral: Address, from: Address, to: Address, units: u64) -> Log {
        let event = Transfer {
            from,
            to,
            value: U256::from(units),
        };
        Log {
            inner: alloy::primitives::Log {
                address: collateral,
                data: event.encode_log_data(),
            },
            ..Default::default()
        }
    }

    fn addr(byte: u8) -> Address {
        Address::from([byte; 20])
    }

    /// The collateral and CTF addresses must come from the SDK's chain table.
    /// Regression pin for #175: this module used to hardcode the bridged USDC.e
    /// contract, which is NOT the collateral Polymarket's CTF holds.
    #[test]
    fn addresses_come_from_the_sdk_chain_table() {
        let chain = chain_config(false).unwrap();
        assert_eq!(
            chain.collateral,
            Address::from_str("0xC011a7E12a19f7B1f670d46F03B03f3342E82DFB").unwrap()
        );
        assert_ne!(
            chain.collateral,
            Address::from_str("0x2791Bca1f2de4661ED88A30C99A7a9449Aa84174").unwrap(),
            "the collateral is not USDC.e"
        );
        assert_eq!(
            chain.conditional_tokens,
            Address::from_str("0x4D97DCd97eC945f40cF65F87097ACe5EA0476045").unwrap()
        );
        // NegRisk configures the same CTF contract plus an adapter.
        let neg = chain_config(true).unwrap();
        assert_eq!(neg.conditional_tokens, chain.conditional_tokens);
        assert_eq!(neg.collateral, chain.collateral);
        assert!(neg.neg_risk_adapter.is_some());
    }

    #[test]
    fn only_collateral_transfers_to_the_holder_count_as_payout() {
        let collateral = addr(0x11);
        let other_token = addr(0x22);
        let holder = addr(0xAA);
        let logs = vec![
            // Someone else's payout on the same market: not ours.
            transfer_log(collateral, addr(0x01), addr(0xBB), 9_000_000),
            // A different token paying us: not the collateral.
            transfer_log(other_token, addr(0x02), holder, 7_000_000),
            // Ours, in two legs (the CTF pays both outcomes the holder kept).
            transfer_log(collateral, addr(0x03), holder, 3_000_000),
            transfer_log(collateral, addr(0x04), holder, 2_000_000),
        ];
        assert_eq!(
            paid_to_holder(&logs, collateral, holder),
            dec!(5),
            "3.000000 + 2.000000 USDC"
        );
    }

    /// The no-op redeem: the transaction mined, the CTF burned nothing of the
    /// caller's, no collateral moved. This must read as zero — the state the
    /// caller reports as unredeemed rather than as cash.
    #[test]
    fn a_mined_but_empty_redeem_pays_nothing() {
        let collateral = addr(0x11);
        let holder = addr(0xAA);
        assert_eq!(paid_to_holder(&[], collateral, holder), Decimal::ZERO);
        // An unrelated event from the collateral (approval, transfer elsewhere).
        let logs = vec![
            transfer_log(collateral, holder, addr(0xBB), 4_000_000),
            transfer_log(collateral, addr(0xCC), addr(0xBB), 1_000_000),
        ];
        assert_eq!(paid_to_holder(&logs, collateral, holder), Decimal::ZERO);
    }

    #[test]
    fn shares_convert_to_six_decimal_base_units() {
        assert_eq!(decimal_to_base_units(dec!(5)), U256::from(5_000_000u64));
        assert_eq!(
            decimal_to_base_units(dec!(0.000001)),
            U256::from(1u64),
            "1 micro-share stays 1 base unit"
        );
        assert_eq!(decimal_to_base_units(dec!(0.0000004)), U256::ZERO);
        assert_eq!(decimal_to_base_units(dec!(-3)), U256::ZERO);
        assert_eq!(base_units_to_decimal(U256::from(5_000_000u64)), dec!(5));
        assert_eq!(base_units_to_decimal(U256::ZERO), Decimal::ZERO);
    }

    #[test]
    fn a_holder_that_is_not_the_signer_is_manual_not_retryable() {
        let config = RedeemConfig {
            enabled: true,
            rpc_url: Some("http://127.0.0.1:1".to_string()),
            holder: addr(0xAA),
            signer: addr(0xBB),
            private_key: None,
        };
        let failure = config.holder_check().unwrap_err();
        assert!(failure.manual, "a proxy-wallet holder needs a human");
        assert!(
            failure.message.contains("proxy/deposit-wallet"),
            "the message has to name the cause: {}",
            failure.message
        );
        let same = RedeemConfig {
            holder: addr(0xAA),
            signer: addr(0xAA),
            ..config
        };
        assert!(same.holder_check().is_ok());
    }

    #[test]
    fn terminal_reverts_stop_the_retries_and_transport_errors_do_not() {
        assert!(looks_permanent(
            "execution reverted: condition not resolved"
        ));
        assert!(looks_permanent(
            "execution reverted: payout denominator is zero"
        ));
        assert!(looks_permanent(
            "ERC1155: insufficient balance for transfer"
        ));
        assert!(!looks_permanent("nonce too low"));
        assert!(!looks_permanent("connection reset by peer"));
        assert!(!looks_permanent("replacement transaction underpriced"));
        assert!(!looks_permanent("gas required exceeds allowance"));
    }

    #[test]
    fn a_result_maps_a_confirmation_to_a_hash_and_a_failure_to_a_reason() {
        let request = RedemptionRequest {
            id: "cond-1".to_string(),
            condition_id: "cond-1".to_string(),
            neg_risk: false,
            outcome_shares: vec![dec!(5), Decimal::ZERO],
            expected_payout_usd: dec!(5),
            winning_token_id: "tok".to_string(),
            venue: String::new(),
        };
        let ok = to_result(
            &request,
            RedeemOutcome::Confirmed {
                tx_hash: "0xabc".to_string(),
                block_number: Some(7),
                paid_usd: dec!(5),
            },
            1_000,
        );
        assert_eq!(ok.tx_hash.as_deref(), Some("0xabc"));
        assert_eq!(ok.block_number, Some(7));
        assert!(ok.failure.is_none());

        let bad = to_result(
            &request,
            RedeemOutcome::Failed {
                message: "RPC connect failed".to_string(),
                manual: false,
            },
            2_000,
        );
        assert!(bad.tx_hash.is_none(), "never a hash without a transfer");
        assert!(!bad.failure.unwrap().manual);
    }

    #[test]
    fn gnosis_safe_proxy_mode_and_prevalidated_signature_and_calldata_encode_correctly() {
        let safe = addr(0xAA);
        let owner = addr(0xBB);
        let proxy_cfg = RedeemConfig {
            enabled: true,
            rpc_url: Some("http://127.0.0.1:1".to_string()),
            holder: safe,
            signer: owner,
            private_key: None,
        };
        assert_eq!(
            proxy_cfg.execution_mode(),
            RedeemExecutionMode::GnosisSafeProxy { safe, owner }
        );
        let eoa_cfg = RedeemConfig {
            holder: owner,
            ..proxy_cfg
        };
        assert_eq!(eoa_cfg.execution_mode(), RedeemExecutionMode::DirectEoa);

        // Gnosis Safe v=1 pre-validated signature: 12 zero bytes + 20-byte owner + 32 zero bytes + 0x01.
        let sig = encode_safe_prevalidated_signature(owner);
        assert_eq!(sig.len(), 65);
        assert!(sig[..12].iter().all(|&b| b == 0));
        assert_eq!(&sig[12..32], owner.as_slice());
        assert!(sig[32..64].iter().all(|&b| b == 0));
        assert_eq!(sig[64], 1u8);

        // Verify CTF redeem / merge and NegRisk redeem ABI selectors match Solidity signatures.
        let cond = B256::from([0x33; 32]);
        let collateral = addr(0x11);
        let redeem_data = encode_ctf_redeem_calldata(collateral, cond);
        assert_eq!(
            &redeem_data[..4],
            &IConditionalTokens::redeemPositionsCall::SELECTOR
        );
        let decoded_redeem =
            IConditionalTokens::redeemPositionsCall::abi_decode(&redeem_data).unwrap();
        assert_eq!(decoded_redeem.collateralToken, collateral);
        assert_eq!(decoded_redeem.parentCollectionId, B256::ZERO);
        assert_eq!(decoded_redeem.conditionId, cond);
        assert_eq!(
            decoded_redeem.indexSets,
            vec![U256::from(1u8), U256::from(2u8)]
        );

        let merge_data = encode_ctf_merge_calldata(collateral, cond, U256::from(10_000_000u64));
        assert_eq!(
            &merge_data[..4],
            &IConditionalTokens::mergePositionsCall::SELECTOR
        );
        let decoded_merge =
            IConditionalTokens::mergePositionsCall::abi_decode(&merge_data).unwrap();
        assert_eq!(decoded_merge.amount, U256::from(10_000_000u64));

        let neg_data =
            encode_negrisk_redeem_calldata(cond, vec![U256::from(5_000_000u64), U256::ZERO]);
        assert_eq!(
            &neg_data[..4],
            &INegRiskAdapter::redeemPositionsCall::SELECTOR
        );
    }

    #[test]
    fn encodes_magic_proxy_factory_calldata_with_type_code_call() {
        let target = addr(0x44);
        let cond = B256::from([0x55; 32]);
        let inner = encode_ctf_redeem_calldata(addr(0x11), cond);
        let wrapped = encode_magic_proxy_calldata(target, inner.clone());
        assert_eq!(&wrapped[..4], &IProxyWalletFactory::proxyCall::SELECTOR);
        let decoded = IProxyWalletFactory::proxyCall::abi_decode(&wrapped).unwrap();
        assert_eq!(decoded.calls.len(), 1);
        assert_eq!(decoded.calls[0].typeCode, PROXY_CALL_TYPE_CALL);
        assert_eq!(decoded.calls[0].to, target);
        assert_eq!(decoded.calls[0].value, U256::ZERO);
        assert_eq!(decoded.calls[0].data, inner);
    }

    #[test]
    fn builder_hmac_signature_is_deterministic_url_safe_base64() {
        let secret = URL_SAFE.encode(b"test-builder-secret-key-32-bytes");
        let s1 = builder_hmac_signature(&secret, 1_700_000_000, "POST", "/submit", "{}").unwrap();
        let s2 = builder_hmac_signature(&secret, 1_700_000_000, "post", "/submit", "{}").unwrap();
        let s3 = builder_hmac_signature(&secret, 1_700_000_001, "POST", "/submit", "{}").unwrap();
        assert_eq!(s1, s2);
        assert_ne!(s1, s3);
        assert!(!s1.contains("+") && !s1.contains("/"));
    }

    #[test]
    fn relayer_fallback_triggers_only_on_gas_rpc_or_non_safe_errors() {
        assert!(should_fallback_to_relayer(
            "ProxyWalletFactory::proxy send failed: insufficient funds for gas * price + value"
        ));
        assert!(should_fallback_to_relayer(
            "holder 0x123 does not respond as a Gnosis Safe (getThreshold failed: reverted)"
        ));
        assert!(should_fallback_to_relayer(
            "RPC timeout while submitting tx"
        ));
        assert!(!should_fallback_to_relayer(
            "execution reverted: condition not resolved"
        ));
        assert!(!should_fallback_to_relayer(
            "execution reverted: already redeemed"
        ));
        assert!(!should_fallback_to_relayer(
            "ERC1155: insufficient balance for transfer"
        ));
        assert!(
            should_fallback_to_relayer("insufficient balance for gas * price + value"),
            "0-POL gas error must NOT be treated as permanent ERC1155 revert"
        );
    }

    #[test]
    fn redeem_and_relayer_debug_and_errors_redact_secrets() {
        let cfg = RedeemConfig {
            enabled: true,
            rpc_url: Some("https://polygon-mainnet.g.alchemy.com/v2/secret_alchemy_key_123".into()),
            holder: addr(0xAA),
            signer: addr(0xBB),
            private_key: Some("0xsecret_privkey_hex_999".into()),
        };
        let cfg_dbg = format!("{cfg:?}");
        assert!(!cfg_dbg.contains("secret_alchemy_key_123"));
        assert!(!cfg_dbg.contains("secret_privkey_hex_999"));

        let rel = RelayerConfig {
            url: DEFAULT_RELAYER_URL.into(),
            api_key: "builder_key_secret".into(),
            secret: "builder_hmac_secret".into(),
            passphrase: "builder_pass_secret".into(),
        };
        let rel_dbg = format!("{rel:?}");
        assert!(!rel_dbg.contains("builder_key_secret"));
        assert!(!rel_dbg.contains("builder_hmac_secret"));
        assert!(!rel_dbg.contains("builder_pass_secret"));

        let msg = classify_message(
            "error sending request for url (https://polygon-mainnet.g.alchemy.com/v2/my_secret_key?apikey=tok123)",
        );
        assert!(!msg.contains("tok123"));

        let h1 = relayer_safe_tx_hash(addr(0xAA), addr(0x11), &[1, 2, 3], U256::from(7u64));
        let h2 = relayer_safe_tx_hash(addr(0xAA), addr(0x11), &[1, 2, 3], U256::from(8u64));
        assert_ne!(h1, h2);
    }
}
