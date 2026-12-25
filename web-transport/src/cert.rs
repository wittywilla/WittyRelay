// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! The certificate browsers know this node by.
//!
//! A browser that is given an address needs the certificate's hash with it, so the certificate must never change. It is
//! made from the node's own key, the same one every time, and nothing has to be kept.

use libp2p_identity::Keypair;
use p256::ecdsa::{DerSignature, SigningKey, signature::Signer};
use str0m::config::DtlsCert;

const FOR: &[u8] = b"wittyrelay webrtc certificate";

fn tlv(tag: u8, parts: &[&[u8]]) -> Vec<u8> {
    let len: usize = parts.iter().map(|p| p.len()).sum();
    let mut out = vec![tag];
    match len {
        0..=127 => out.push(len as u8),
        128..=255 => out.extend([0x81, len as u8]),
        _ => out.extend([0x82, (len >> 8) as u8, len as u8]),
    }
    parts.iter().for_each(|p| out.extend_from_slice(p));
    out
}

/// The certificate of the node with this key.
pub(crate) fn of(keypair: &Keypair) -> Result<DtlsCert, String> {
    let seed = keypair
        .derive_secret(FOR)
        .ok_or("this kind of key can't be used")?;
    let key = SigningKey::from_slice(&seed).map_err(|e| e.to_string())?;
    // 1.2.840.10045.4.3.2, ecdsa-with-SHA256
    let signed_with = tlv(0x30, &[&[6, 8, 0x2a, 0x86, 0x48, 0xce, 0x3d, 4, 3, 2]]);
    let name = tlv(
        0x30,
        &[&tlv(
            0x31,
            &[&tlv(0x30, &[&[6, 3, 0x55, 4, 3], &tlv(0x0c, &[b"WebRTC"])])],
        )],
    );
    let valid = tlv(
        0x30,
        &[
            &tlv(0x17, &[b"200101000000Z"]),
            &tlv(0x18, &[b"99991231235959Z"]),
        ],
    );
    // 1.2.840.10045.2.1 ecPublicKey, 1.2.840.10045.3.1.7 prime256v1
    let kind = tlv(
        0x30,
        &[
            &[6, 7, 0x2a, 0x86, 0x48, 0xce, 0x3d, 2, 1],
            &[6, 8, 0x2a, 0x86, 0x48, 0xce, 0x3d, 3, 1, 7],
        ],
    );
    let point = key.verifying_key().to_sec1_point(false);
    let public = tlv(0x30, &[&kind, &tlv(3, &[&[0], point.as_bytes()])]);
    let body = tlv(
        0x30,
        &[
            &[0xa0, 3, 2, 1, 2],
            &[2, 1, 1],
            &signed_with,
            &name,
            &valid,
            &name,
            &public,
        ],
    );
    let signature: DerSignature = key.sign(&body);
    let public = tlv(0xa1, &[&tlv(3, &[&[0], point.as_bytes()])]);
    let secret = tlv(0x30, &[&[2, 1, 1], &tlv(4, &[&seed]), &public]);
    Ok(DtlsCert {
        certificate: tlv(
            0x30,
            &[&body, &signed_with, &tlv(3, &[&[0], signature.as_bytes()])],
        ),
        // PKCS#8
        private_key: tlv(0x30, &[&[2, 1, 0], &kind, &tlv(4, &[&secret])]),
    })
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_same_key_makes_the_same_certificate() {
        let key = libp2p_identity::Keypair::ed25519_from_bytes([7; 32]).unwrap();
        let (a, b) = (super::of(&key).unwrap(), super::of(&key).unwrap());
        assert_eq!(a.certificate, b.certificate);
        let other = libp2p_identity::Keypair::ed25519_from_bytes([8; 32]).unwrap();
        assert_ne!(a.certificate, super::of(&other).unwrap().certificate);
    }
}
