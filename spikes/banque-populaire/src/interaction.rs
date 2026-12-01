// SPDX-License-Identifier: AGPL-3.0-or-later
//! A terminal [`Interaction`]: the spike plays the part the web app will play
//! later, so the SDK's interactive contract is exercised for real.

use std::io::{BufRead, Write};

use solde_connector_sdk::async_trait;
use solde_connector_sdk::{
    Challenge, ChallengeResponse, Interaction, InteractionError, SecretString,
};

/// Asks on stdin, in the terminal that runs the probe.
pub struct TerminalInteraction;

#[async_trait]
impl Interaction for TerminalInteraction {
    async fn challenge(&self, challenge: Challenge) -> Result<ChallengeResponse, InteractionError> {
        tokio::task::spawn_blocking(move || ask(challenge))
            .await
            .map_err(|_| InteractionError::Cancelled)?
    }
}

fn ask(challenge: Challenge) -> Result<ChallengeResponse, InteractionError> {
    match challenge {
        Challenge::AppValidation { label } => {
            prompt(&format!("{label}\n  press Enter once done"));
            read_line().map(|_| ChallengeResponse::Validated)
        }
        Challenge::Otp { label } => {
            prompt(&label);
            let code = read_line()?;
            if code.trim().is_empty() {
                return Err(InteractionError::Cancelled);
            }
            Ok(ChallengeResponse::Code(SecretString::new(code.trim())))
        }
        Challenge::Choice { label, options } => {
            prompt(&label);
            for (index, option) in options.iter().enumerate() {
                println!("  {}. {}", index + 1, option);
            }
            prompt("  number");
            let answer = read_line()?;
            let chosen = answer
                .trim()
                .parse::<usize>()
                .ok()
                .filter(|chosen| (1..=options.len()).contains(chosen))
                .ok_or(InteractionError::Cancelled)?;
            Ok(ChallengeResponse::Chosen(chosen - 1))
        }
        Challenge::Redirect { label, url } => {
            prompt(&format!("{label}\n  open: {url}"));
            prompt("  callback URL");
            let callback = read_line()?;
            if callback.trim().is_empty() {
                return Err(InteractionError::Cancelled);
            }
            Ok(ChallengeResponse::Redirected {
                callback_url: SecretString::new(callback.trim()),
            })
        }
        _ => Err(InteractionError::Cancelled),
    }
}

fn prompt(text: &str) {
    println!("{text}");
    print!("> ");
    let _ = std::io::stdout().flush();
}

fn read_line() -> Result<String, InteractionError> {
    let mut line = String::new();
    let read = std::io::stdin()
        .lock()
        .read_line(&mut line)
        .map_err(|_| InteractionError::Cancelled)?;
    if read == 0 {
        return Err(InteractionError::Cancelled);
    }
    Ok(line)
}
