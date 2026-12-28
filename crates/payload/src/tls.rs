//! Has the proxy's certificates accepted in this process, without touching Windows' list of roots.
//!
//! Windows still does all of the checking. Only what it says about our CA being unknown is taken back,
//! and only for a chain that ends in exactly that CA. A wrong host, a date that has passed or a bad
//! signature stays an error, and every other certificate is judged as always.

use std::ffi::c_void;
use std::slice;

use pawcord_hooks::{HookError, HookGuard};
use pawcord_plugin_api::hosts;
use pawcord_scanner::PeImage;
use windows::Win32::Foundation::{
    CERT_E_CHAINING, CERT_E_UNTRUSTEDROOT, CRYPT_E_NO_REVOCATION_CHECK, CRYPT_E_REVOCATION_OFFLINE,
    FILETIME,
};
use windows::Win32::Security::Cryptography::{
    CERT_CHAIN_CONTEXT, CERT_CHAIN_PARA, CERT_CHAIN_POLICY_ALLOW_UNKNOWN_CA_FLAG,
    CERT_CHAIN_POLICY_IGNORE_ALL_REV_UNKNOWN_FLAGS, CERT_CHAIN_POLICY_PARA, CERT_CHAIN_POLICY_SSL,
    CERT_CHAIN_POLICY_STATUS, CERT_CONTEXT, CERT_TRUST_IS_OFFLINE_REVOCATION,
    CERT_TRUST_IS_PARTIAL_CHAIN, CERT_TRUST_IS_UNTRUSTED_ROOT,
    CERT_TRUST_REVOCATION_STATUS_UNKNOWN, HCERTCHAINENGINE, HCERTSTORE, HTTPSPolicyCallbackData,
};
use windows::core::{BOOL, HRESULT, PCSTR};

use crate::{Import, STATE};

/// What an unknown CA without a revocation list leads to, and nothing else.
const FORGIVEN_FLAGS: u32 = CERT_TRUST_IS_UNTRUSTED_ROOT
    | CERT_TRUST_IS_PARTIAL_CHAIN
    | CERT_TRUST_REVOCATION_STATUS_UNKNOWN
    | CERT_TRUST_IS_OFFLINE_REVOCATION;
const FORGIVEN_ERRORS: [HRESULT; 4] = [
    CERT_E_UNTRUSTEDROOT,
    CERT_E_CHAINING,
    CRYPT_E_NO_REVOCATION_CHECK,
    CRYPT_E_REVOCATION_OFFLINE,
];

type GetChain = unsafe extern "system" fn(
    HCERTCHAINENGINE,
    *const CERT_CONTEXT,
    *const FILETIME,
    HCERTSTORE,
    *const CERT_CHAIN_PARA,
    u32,
    *const c_void,
    *mut *mut CERT_CHAIN_CONTEXT,
) -> BOOL;
type VerifyPolicy = unsafe extern "system" fn(
    PCSTR,
    *const CERT_CHAIN_CONTEXT,
    *const CERT_CHAIN_POLICY_PARA,
    *mut CERT_CHAIN_POLICY_STATUS,
) -> BOOL;

static GET_CHAIN: Import = Import::new("crypt32.dll", "CertGetCertificateChain");
static VERIFY_POLICY: Import = Import::new("crypt32.dll", "CertVerifyCertificateChainPolicy");
pub static IMPORTS: [&Import; 2] = [&GET_CHAIN, &VERIFY_POLICY];
static GET_CHAIN_GUARD: HookGuard = HookGuard::new("CertGetCertificateChain");
static VERIFY_POLICY_GUARD: HookGuard = HookGuard::new("CertVerifyCertificateChainPolicy");

pub fn install(image: &PeImage) -> Result<(), HookError> {
    // SAFETY: both detours have the signature of their function.
    unsafe {
        VERIFY_POLICY.install(image, verify_policy as *const ())?;
        GET_CHAIN.install(image, get_chain as *const ())
    }
}

/// # Safety
/// As the real function.
#[allow(clippy::too_many_arguments)]
unsafe extern "system" fn get_chain(
    engine: HCERTCHAINENGINE,
    certificate: *const CERT_CONTEXT,
    time: *const FILETIME,
    store: HCERTSTORE,
    parameters: *const CERT_CHAIN_PARA,
    flags: u32,
    reserved: *const c_void,
    result: *mut *mut CERT_CHAIN_CONTEXT,
) -> BOOL {
    // SAFETY: the type of this function, and the caller's own arguments.
    let ok = unsafe {
        GET_CHAIN.real::<GetChain>()(
            engine,
            certificate,
            time,
            store,
            parameters,
            flags,
            reserved,
            result,
        )
    };
    if ok.as_bool() && !result.is_null() {
        GET_CHAIN_GUARD.run(|| {
            // SAFETY: on success this is a new context that nobody else has yet.
            unsafe {
                if ends_in_our_ca(*result) {
                    forgive(*result);
                }
            }
        });
    }
    ok
}

/// # Safety
/// As the real function.
unsafe extern "system" fn verify_policy(
    policy: PCSTR,
    chain: *const CERT_CHAIN_CONTEXT,
    parameters: *const CERT_CHAIN_POLICY_PARA,
    status: *mut CERT_CHAIN_POLICY_STATUS,
) -> BOOL {
    // SAFETY: the type of this function.
    let real = unsafe { VERIFY_POLICY.real::<VerifyPolicy>() };
    // SAFETY: the caller's own arguments.
    let ok = unsafe { real(policy, chain, parameters, status) };
    if !ok.as_bool() || status.is_null() {
        return ok;
    }
    let verdict = VERIFY_POLICY_GUARD.run(|| {
        // SAFETY: the real function has just used all of these.
        unsafe {
            if !ends_in_our_ca(chain) {
                Verdict::Keep
            } else if !is_for_routed_host(policy, parameters) {
                Verdict::Refuse
            } else if FORGIVEN_ERRORS.contains(&HRESULT((*status).dwError as i32)) {
                Verdict::AskAgain(allow(parameters))
            } else {
                Verdict::Keep
            }
        }
    });
    match verdict {
        // Windows stops at the first error, so another may be behind it, such as a wrong host. Asked
        // again without the ones to forgive, it says so.
        // SAFETY: the caller's arguments, but for parameters of our own that live through the call.
        Some(Verdict::AskAgain(parameters)) => unsafe { real(policy, chain, &parameters, status) },
        Some(Verdict::Refuse) => {
            // SAFETY: not null, and the caller's to be written to.
            unsafe {
                if (*status).dwError == 0 {
                    (*status).dwError = CERT_E_UNTRUSTEDROOT.0 as u32;
                }
            }
            ok
        }
        Some(Verdict::Keep) | None => ok,
    }
}

enum Verdict {
    Keep,
    Refuse,
    AskAgain(CERT_CHAIN_POLICY_PARA),
}

/// Our CA is limited to Discord's domains, but Windows does not apply the limits in a root to what it
/// signed. So they are applied here, to the host that is connected to.
///
/// # Safety
/// The arguments must fit each other as the real function wants.
unsafe fn is_for_routed_host(policy: PCSTR, parameters: *const CERT_CHAIN_POLICY_PARA) -> bool {
    if policy.0 != CERT_CHAIN_POLICY_SSL.0 {
        return false;
    }
    // SAFETY: with this policy, the extra parameters are of this type, and its name has a zero at the end.
    unsafe {
        parameters
            .as_ref()
            .and_then(|parameters| {
                parameters
                    .pvExtraPolicyPara
                    .cast::<HTTPSPolicyCallbackData>()
                    .as_ref()
            })
            .filter(|extra| !extra.pwszServerName.is_null())
            .and_then(|extra| extra.pwszServerName.to_string().ok())
            .is_some_and(|host| hosts::is_routed(&host))
    }
}

/// The same parameters, but an unknown CA and a missing revocation list are no errors.
///
/// # Safety
/// `parameters` must be null or valid.
unsafe fn allow(parameters: *const CERT_CHAIN_POLICY_PARA) -> CERT_CHAIN_POLICY_PARA {
    // SAFETY: the caller's promise.
    let mut parameters =
        unsafe { parameters.as_ref() }
            .copied()
            .unwrap_or(CERT_CHAIN_POLICY_PARA {
                cbSize: size_of::<CERT_CHAIN_POLICY_PARA>() as u32,
                ..Default::default()
            });
    parameters.dwFlags |=
        CERT_CHAIN_POLICY_ALLOW_UNKNOWN_CA_FLAG | CERT_CHAIN_POLICY_IGNORE_ALL_REV_UNKNOWN_FLAGS;
    parameters
}

/// # Safety
/// `first` must be null or lead to `count` pointers.
unsafe fn pointers<'a, T>(first: *mut *mut T, count: u32) -> &'a [*mut T] {
    if first.is_null() {
        return &[];
    }
    // SAFETY: the caller's promise.
    unsafe { slice::from_raw_parts(first, count as usize) }
}

/// Whether there is one chain, and the certificate at its end is our CA, byte for byte. That the others
/// were really signed by it is for Windows to say, by a flag that is never taken back.
///
/// # Safety
/// `context` must be null or a chain context.
unsafe fn ends_in_our_ca(context: *const CERT_CHAIN_CONTEXT) -> bool {
    let Some(state) = STATE.get() else {
        return false;
    };
    // SAFETY: Windows made the context, so its pointers are valid for the counts next to them.
    unsafe {
        let Some(context) = context.as_ref() else {
            return false;
        };
        let [chain] = pointers(context.rgpChain, context.cChain) else {
            return false;
        };
        let Some(&last) = pointers((**chain).rgpElement, (**chain).cElement).last() else {
            return false;
        };
        let Some(certificate) = (*last).pCertContext.as_ref() else {
            return false;
        };
        !certificate.pbCertEncoded.is_null()
            && slice::from_raw_parts(
                certificate.pbCertEncoded,
                certificate.cbCertEncoded as usize,
            ) == state.ca
    }
}

/// # Safety
/// `context` must be a chain context nobody else uses.
unsafe fn forgive(context: *mut CERT_CHAIN_CONTEXT) {
    // SAFETY: as in `ends_in_our_ca`, and nobody else reads it meanwhile.
    unsafe {
        (*context).TrustStatus.dwErrorStatus &= !FORGIVEN_FLAGS;
        for &chain in pointers((*context).rgpChain, (*context).cChain) {
            (*chain).TrustStatus.dwErrorStatus &= !FORGIVEN_FLAGS;
            for &element in pointers((*chain).rgpElement, (*chain).cElement) {
                (*element).TrustStatus.dwErrorStatus &= !FORGIVEN_FLAGS;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    //! Asks the verifier that Phoenix uses, which asks Windows.

    use pawcord_cert::{CertAuthority, crypto_provider};
    use pawcord_plugin_api::bridge::Settings;
    use pawcord_scanner::PeImage;
    use rustls::client::danger::ServerCertVerifier;
    use rustls::pki_types::{ServerName, UnixTime};
    use rustls::sign::CertifiedKey;
    use rustls_platform_verifier::Verifier;
    use time::{Duration, OffsetDateTime};

    use crate::{STATE, State};

    const HOST: &str = "gateway.discord.gg";

    fn check(verifier: &Verifier, key: &CertifiedKey, host: &str) -> Result<(), rustls::Error> {
        let name = ServerName::try_from(host.to_owned()).unwrap();
        verifier
            .verify_server_cert(&key.cert[0], &key.cert[1..], &name, &[], UnixTime::now())
            .map(drop)
    }

    #[test]
    fn only_good_certificates_of_our_ca_are_accepted() {
        let (ours, foreign) = (
            CertAuthority::generate().unwrap(),
            CertAuthority::generate().unwrap(),
        );
        let now = OffsetDateTime::now_utc();
        let day = Duration::DAY;
        let good = ours.leaf(HOST).unwrap();
        let verifier = Verifier::new(crypto_provider()).unwrap();
        assert!(
            check(&verifier, &good, HOST).is_err(),
            "accepted without the hooks"
        );

        let settings = Settings {
            port: 1,
            ca: "".into(),
            log: "".into(),
            state: "".into(),
            mode: Default::default(),
        };
        let ca = ours.certificate_der().to_vec();
        assert!(
            STATE
                .set(State {
                    settings,
                    ca,
                    dll: "".into()
                })
                .is_ok()
        );
        super::install(&PeImage::current().unwrap()).unwrap();

        check(&verifier, &good, HOST).unwrap();
        let refused = |what: &str, key: &CertifiedKey, host: &str| {
            let result = check(&verifier, key, host);
            println!("{what}: {result:?}");
            assert!(result.is_err(), "{what} was accepted");
        };
        refused("another host", &good, "discord.com");
        refused(
            "a past date",
            &ours.issue(HOST, now - day * 9, now - day * 2).unwrap(),
            HOST,
        );
        refused(
            "a future date",
            &ours.issue(HOST, now + day * 2, now + day * 9).unwrap(),
            HOST,
        );
        refused(
            "a host outside the CA's limits",
            &ours.issue("example.com", now - day, now + day).unwrap(),
            "example.com",
        );
        refused("another CA", &foreign.leaf(HOST).unwrap(), HOST);
        // Has our CA's name, and our CA next to it, but not its signature.
        let mut forged = CertifiedKey::clone(&foreign.leaf(HOST).unwrap());
        forged.cert[1] = ours.certificate_der().clone();
        refused("a forged signature", &forged, HOST);
        let mut alone = CertifiedKey::clone(&foreign.leaf(HOST).unwrap());
        alone.cert.truncate(1);
        refused("a chain without its CA", &alone, HOST);
    }
}
