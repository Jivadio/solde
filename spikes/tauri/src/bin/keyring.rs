//! S7 / keyring: write, read and delete one opaque secret in the OS credential
//! store, then prove a missing entry is reported as such instead of panicking.
//!
//! The secret stands in for the master key: a real `MasterKey` is
//! `Zeroizing` and has no `Debug`, so the probe only ever prints its length.

use std::time::{SystemTime, UNIX_EPOCH};

const SERVICE: &str = "solde-s7-probe";
const ACCOUNT: &str = "master-key";

fn main() -> Result<(), Box<dyn std::error::Error>> {
    println!(
        "os = {} arch = {}",
        std::env::consts::OS,
        std::env::consts::ARCH
    );

    let entry = keyring::Entry::new(SERVICE, ACCOUNT)?;
    // A 32-byte master key, hex-encoded.
    let stamp = SystemTime::now().duration_since(UNIX_EPOCH)?.as_micros();
    let secret = format!("{stamp:032x}{stamp:032x}");

    match entry.set_password(&secret) {
        Ok(()) => println!("set = ok ({} bytes)", secret.len()),
        Err(err) => {
            println!("set = err: {err}");
            return Ok(());
        }
    }

    match entry.get_password() {
        Ok(read) => println!(
            "get = ok ({} bytes, matches = {})",
            read.len(),
            read == secret
        ),
        Err(err) => println!("get = err: {err}"),
    }

    match entry.delete_credential() {
        Ok(()) => println!("delete = ok"),
        Err(err) => println!("delete = err: {err}"),
    }

    match entry.get_password() {
        Ok(_) => println!("get_after_delete = still present"),
        Err(keyring::Error::NoEntry) => println!("get_after_delete = NoEntry (expected)"),
        Err(err) => println!("get_after_delete = err: {err}"),
    }

    match entry.delete_credential() {
        Ok(()) => println!("delete_again = ok"),
        Err(keyring::Error::NoEntry) => println!("delete_again = NoEntry (expected)"),
        Err(err) => println!("delete_again = err: {err}"),
    }

    Ok(())
}
