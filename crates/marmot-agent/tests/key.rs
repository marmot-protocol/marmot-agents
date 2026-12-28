//! `marmot-agent key`, as the install scripts will ask for it (D-245): a public key in the form that they
//! want, or a failure that prints nothing where the key would be.

use std::process::Command;

// NIP-19's own example.
const NPUB: &str = "npub10elfcs4fr0l0r8af98jlmgdh9c8tcxjvz9qkw038js35mp4dma8qzvjptg";
const HEX: &str = "7e7e9c42a91bfef19fa929e5fda1b72e0ebc1a4c1141673e2794234d86addf4e";

/// How `marmot-agent key` ends, and what it says on standard output and on standard error.
fn key(args: &[&str]) -> (Option<i32>, String, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_marmot-agent"))
        .arg("key")
        .args(args)
        .output()
        .unwrap();
    let text = |bytes| String::from_utf8(bytes).unwrap();
    (out.status.code(), text(out.stdout), text(out.stderr))
}

#[test]
fn a_key_is_printed_in_the_form_asked_for_whichever_way_it_is_given() {
    let prints = |key: &str| (Some(0), format!("{key}\n"), String::new());
    let pasted = format!(" {NPUB}\n");
    for given in [
        HEX,
        NPUB,
        &HEX.to_uppercase(),
        &NPUB.to_uppercase(),
        &pasted,
    ] {
        assert_eq!(key(&[given]), prints(HEX), "{given}");
        assert_eq!(key(&["npub", given]), prints(NPUB), "{given}");
    }
}

#[test]
fn what_is_no_public_key_fails_and_prints_no_key() {
    let npub = bech32::Hrp::parse("npub").unwrap();
    let npub_of = |bytes: &[u8]| bech32::encode::<bech32::Bech32>(npub, bytes).unwrap();
    let refused = (
        Some(1),
        String::new(),
        "marmot-agent: not a public key in hex or as an npub\n".to_string(),
    );
    for (what, given) in [
        ("a wrong checksum", NPUB.replace("zvjptg", "zvjptq")),
        ("two cases", NPUB.replace("npub", "NPUB")),
        ("short hex", HEX[2..].to_string()),
        ("long hex", format!("{HEX}00")),
        ("a short npub", npub_of(&[7; 31])),
        ("a long npub", npub_of(&[7; 33])),
        ("no key", "npub".to_string()),
    ] {
        assert_eq!(key(&[&given]), refused, "{what}");
        assert_eq!(key(&["npub", &given]), refused, "{what}, as an npub");
    }
}
