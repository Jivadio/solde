# Fake Bank fixtures

Hand-written, entirely fictional responses of the imaginary Fake Bank API
(`https://fake-bank.invalid`). No real person, account or transaction.
They follow the fixture format documented in `solde_connector_sdk::http`.

Each directory is a scenario; tests load `day1/` and then overlay another
directory on top of it (`FixtureSet::from_dirs`).

| Directory | Scenario |
|---|---|
| `day1/` | First sync, on 2026-01-15 (tests fix the clock to that date): session check, login with SMS code, three accounts, two pages of checking transactions (identical twins on 2026-01-13, one pending, one transaction on the still-open day), savings, and an investment account with two positions and their quotes. |
| `day2/` | Next day (2026-01-16): the pending supermarket payment is now booked (new date and label), the bakery day is complete, a new open-day transaction appears. |
| `expired/` | The saved session is no longer valid (`401` on `/api/session`). |
| `auth-failed/` | Wrong username or password (`401` on `/api/login`). |
| `empty-page/` | The checking account has no transaction at all. |
| `looping/` | Broken pagination: page 1 points to page 1 again. |
| `bad-currency/` | The bank returns an unknown currency code. |
| `otp-rejected/` | The SMS code is refused (`401` on `/api/login/otp`). |
| `otp-retry/` | The first SMS code is refused, then the user asks for a new one and the second attempt succeeds (overlay it on `day1/`). Its two fixtures per URL share the same key, so the replayer serves them in order; none carries a `body_sha256`, which would mean hashing a body that holds a code. |
| `relogin/` | Unattended re-login (ADR-0005), overlaid on `day1/`: the saved session is revoked (`401` on `/api/session`), the bank announces the password alone for the trusted device (`/api/login/next-step`), and the device login (`POST /api/login/device`) returns a new session. |
| `relogin-second-factor/` | Overlaid on `relogin/`: the next step announces a second factor, so the password is never sent. |
| `relogin-after-password/` | Overlaid on `relogin/`: the bank asks for a second factor after the password anyway (`202`). |
| `relogin-refused/` | Overlaid on `relogin/`: the bank refuses the password (`401`). |
| `relogin-unknown-answer/` | Overlaid on `relogin/`: the bank answers the password with something the connector does not recognise as a success. |
| `broken/` | The bank changed its accounts API: `/api/accounts` answers in a shape the connector does not know (`Broken`). Used by the sync engine's source-choice tests. |

The session token and the `SID` cookie in `day1/03-login-otp.json` (and in
`otp-retry/03-login-otp-b.json`, which replays the same successful answer)
contain the test canary `CANARY-7f3a9c`: tests check it never reaches the logs.
The same answer names the device the bank now trusts (`device-0001`), which
the re-login scenarios need; `relogin/11-login-device.json` carries the canary
in its token too.
Replay is strict: each fixture answers once, in file-name order.
