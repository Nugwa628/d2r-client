//! The client side of BNCS `0xE6` on a QUIC gateway session. A gateway that requires a Battle.net identity sends a
//! challenge right behind the account logon; the client answers with a token, the machine hash and a proof bound to the
//! challenge and to the TLS exporter of the gateway connection. A gateway that does not require it sends nothing, so the
//! probe after the logon times out and the sign-in goes on. TCP gateways never challenge and are never delayed.

use std::fmt;
use std::time::Duration;

use d2_bnet::bncs_server as bs;
use d2_bnet::session::{BncsSession, RealmResult};
#[cfg(feature = "quic")]
use d2_bnet::bncs_client as bc;
#[cfg(feature = "quic")]
use d2_bnet::session::RealmError;

/// How long an auto-detecting logon waits for a challenge: a challenging gateway sends it in the same flight as the
/// logon answer (typically < 1 ms), so this bounds only the one-time wait on a Phase 1 gateway while tolerating WAN
/// retransmission jitter. Set [`ENV_REQUIRE_IDENTITY`]`=1` to wait the full session timeout and fail closed if no
/// challenge arrives.
pub const GATEWAY_IDENTITY_PROBE_TIMEOUT: Duration = Duration::from_millis(1500);

/// Environment variable requiring a Phase 2 gateway `0xE6` identity challenge (`1` or `true` fails closed on timeout
/// instead of falling back to Phase 1 logon).
pub const ENV_REQUIRE_IDENTITY: &str = "D2R_REALM_REQUIRE_IDENTITY";

/// True when `ENV_REQUIRE_IDENTITY` is set to `1` or `true` (case-insensitive).
#[cfg(feature = "quic")]
fn env_require_identity() -> bool {
    std::env::var(ENV_REQUIRE_IDENTITY)
        .ok()
        .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true"))
}

/// The sign-in text of a realm that challenges while this client has no identity to present (`--no-realm-proof`, or no
/// startup Battle.net login).
pub const IDENTITY_REQUIRED_MESSAGE: &str =
    "This realm requires Battle.net identity verification. Sign in to Battle.net and remove --no-realm-proof to continue.";

/// True for the local sign-in texts of this module, which `worker::describe` shows as they are.
pub fn is_identity_notice(message: &str) -> bool {
    message == IDENTITY_REQUIRED_MESSAGE || message == d2_gs::d2r::SESSION_EXPIRED_MESSAGE
}

/// The user's words for a refused `0xE6` verdict (`bs::RealmIdentityResult` codes 1 to 4).
pub fn realm_identity_refusal_text(code: u32) -> &'static str {
    match bs::RealmIdentityResult::from_u32(code) {
        Some(bs::RealmIdentityResult::BadProof) => "Battle.net identity verification failed. Please check your Battle.net login and try again.",
        Some(bs::RealmIdentityResult::BoundToAnotherIdentity) => "This realm account is bound to another Battle.net identity.",
        Some(bs::RealmIdentityResult::Expired) => "Battle.net identity verification expired. Please try signing in again.",
        Some(bs::RealmIdentityResult::NotRequired) => "This realm refused the Battle.net identity proof because it was not required.",
        Some(bs::RealmIdentityResult::Ok) | None => "Battle.net identity verification was refused by the realm.",
    }
}

/// What a `0xE6` answer carries. The token and the proof are secrets: `Debug` prints their lengths only.
pub struct GatewayIdentityPresentation {
    pub token: Vec<u8>,
    pub machine_hash: [u8; bnet_crypt_vm::MACHINE_HASH_SIZE],
    pub proof: Vec<u8>,
}

impl fmt::Debug for GatewayIdentityPresentation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GatewayIdentityPresentation")
            .field("token_len", &self.token.len())
            .field("proof_len", &self.proof.len())
            .finish_non_exhaustive()
    }
}

/// Answers the gateway's identity challenge, if it sends one, on a freshly logged-on session.
#[cfg(feature = "quic")]
pub fn complete_gateway_identity(bncs: &mut BncsSession) -> RealmResult<()> {
    if !bncs.is_quic() {
        return Ok(());
    }
    complete_gateway_identity_with_policy(
        bncs,
        GATEWAY_IDENTITY_PROBE_TIMEOUT,
        env_require_identity(),
        prepared_presentation,
    )
}

/// Without the `quic` feature no session can be a QUIC gateway session.
#[cfg(not(feature = "quic"))]
pub fn complete_gateway_identity(_bncs: &mut BncsSession) -> RealmResult<()> {
    Ok(())
}

/// The startup-prepared Battle.net login as the presentation for `nonce` and the gateway connection's `exporter`.
#[cfg(feature = "quic")]
fn prepared_presentation(nonce: [u8; 32], exporter: [u8; 32]) -> RealmResult<GatewayIdentityPresentation> {
    let no_identity = || RealmError::Protocol(IDENTITY_REQUIRED_MESSAGE.into());
    if super::is_disabled() {
        return Err(no_identity());
    }
    let ready = super::prepared_login().ok_or_else(no_identity)?;
    let proof = ready.prove(nonce, exporter).ok_or_else(|| RealmError::Protocol(d2_gs::d2r::SESSION_EXPIRED_MESSAGE.into()))?;
    Ok(GatewayIdentityPresentation { token: ready.token().to_vec(), machine_hash: ready.machine_hash(), proof: proof.to_vec() })
}

/// [`complete_gateway_identity`] with the caller's probe timeout and prover, which gets the challenge and the exporter.
#[cfg(feature = "quic")]
pub fn complete_gateway_identity_with(
    bncs: &mut BncsSession,
    probe_timeout: Duration,
    prove: impl FnMut([u8; 32], [u8; 32]) -> RealmResult<GatewayIdentityPresentation>,
) -> RealmResult<()> {
    complete_gateway_identity_with_policy(bncs, probe_timeout, false, prove)
}

/// [`complete_gateway_identity_with`] with explicit `require_identity` policy: when `true`, waits up to the full
/// session timeout for `0xE6` and fails closed on timeout instead of treating the gateway as Phase 1.
#[cfg(feature = "quic")]
pub fn complete_gateway_identity_with_policy(
    bncs: &mut BncsSession,
    probe_timeout: Duration,
    require_identity: bool,
    mut prove: impl FnMut([u8; 32], [u8; 32]) -> RealmResult<GatewayIdentityPresentation>,
) -> RealmResult<()> {
    if !bncs.is_quic() {
        return Ok(());
    }
    let wait = if require_identity { bncs.config().timeout } else { probe_timeout };
    let challenge = match bncs.wait_for("realm identity challenge", bs::REALM_IDENTITY_PROOF_ID, wait) {
        Ok(bs::BncsServer::RealmIdentityProof(bs::RealmIdentityProof::Challenge { challenge })) => challenge,
        Ok(_) => return Err(RealmError::Protocol("realm sent an unexpected identity proof result".into())),
        Err(RealmError::Timeout { .. }) if !require_identity => return Ok(()),
        Err(e) => return Err(e),
    };
    let nonce: [u8; 32] = challenge.try_into().map_err(|_| RealmError::Protocol("realm sent a malformed Battle.net identity challenge".into()))?;
    let exporter = bncs
        .quic_conn()
        .ok_or_else(|| RealmError::Protocol("identity proof requires a QUIC gateway connection".into()))?
        .channel_binding()?;
    let GatewayIdentityPresentation { token, machine_hash, proof } = prove(nonce, exporter)?;
    if token.len() > bc::MAX_IDENTITY_TOKEN_LEN || proof.len() > bc::MAX_IDENTITY_PROOF_LEN {
        return Err(RealmError::Protocol("the Battle.net identity proof does not fit the realm protocol".into()));
    }
    bncs.send(bc::RealmIdentityProof { token, machine_hash, proof }.into())?;
    match bncs.wait_for("realm identity", bs::REALM_IDENTITY_PROOF_ID, bncs.config().timeout)? {
        bs::BncsServer::RealmIdentityProof(bs::RealmIdentityProof::Result { code: bs::RealmIdentityResult::Ok }) => Ok(()),
        bs::BncsServer::RealmIdentityProof(bs::RealmIdentityProof::Result { code }) => {
            Err(RealmError::Refused { step: "realm identity", code: code.as_u32(), info: None })
        }
        _ => Err(RealmError::Protocol("realm sent an unexpected identity challenge".into())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use d2_bnet::bncs_client as bc;

    #[test]
    fn refusal_texts_cover_codes_one_to_four_and_unknown_codes() {
        assert_eq!(realm_identity_refusal_text(1), "Battle.net identity verification failed. Please check your Battle.net login and try again.");
        assert_eq!(realm_identity_refusal_text(2), "This realm account is bound to another Battle.net identity.");
        assert_eq!(realm_identity_refusal_text(3), "Battle.net identity verification expired. Please try signing in again.");
        assert_eq!(realm_identity_refusal_text(4), "This realm refused the Battle.net identity proof because it was not required.");
        for code in [0, 5, 0xffff_ffff] {
            assert_eq!(realm_identity_refusal_text(code), "Battle.net identity verification was refused by the realm.");
        }
    }

    #[test]
    fn debug_of_a_presentation_and_of_the_wire_message_never_prints_secret_bytes() {
        let secret = GatewayIdentityPresentation { token: vec![0xAB; 40], machine_hash: [0xCD; 20], proof: vec![0xEF; 4125] };
        let wire = bc::RealmIdentityProof { token: secret.token.clone(), machine_hash: secret.machine_hash, proof: secret.proof.clone() };
        for text in [format!("{secret:?}"), format!("{secret:#?}"), format!("{wire:?}"), format!("{wire:#?}")] {
            assert!(text.contains("token_len") && text.contains("proof_len"), "{text}");
            for needle in ["171", "205", "239", "0xab", "0xcd", "0xef", "ab, ab", "AB", "CD", "EF"] {
                assert!(!text.contains(needle), "{needle} leaked in {text}");
            }
            assert!(!text.contains("machine_hash"), "{text}");
        }
    }

    #[test]
    fn local_notices_are_recognised_and_server_text_is_not() {
        assert!(is_identity_notice(IDENTITY_REQUIRED_MESSAGE));
        assert!(is_identity_notice(d2_gs::d2r::SESSION_EXPIRED_MESSAGE));
        assert!(!is_identity_notice("realm sent a malformed Battle.net identity challenge"));
    }

    #[test]
    fn the_bounds_cover_the_crypto_vm_proof() {
        assert!(bnet_crypt_vm::PROOF_SIZE <= bc::MAX_IDENTITY_PROOF_LEN);
        assert_eq!(bnet_crypt_vm::MACHINE_HASH_SIZE, 20);
    }
}
