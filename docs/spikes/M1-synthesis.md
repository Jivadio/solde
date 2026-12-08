# M1 synthesis — go/no-go matrix

*Milestone M1 of the V1 plan (issue #38). Status: written on 2026-12-01 from the
reports in this folder. This page adds no measurement of its own: every verdict
below is quoted from its report, and where a report leaves the decision to the
maintainer, it stays open here until the maintainer takes it (decision 1, taken
on 2026-12-08, § 3).*

M1 asks for seven reports with an explicit decision, a waiver in
[`docs/release/waivers.md`](../release/waivers.md) for every no-go, and the
"bank → V1 route" matrix in the [README](../../README.md#bank-support-matrix).
It also sets two rules:

- a **Trade Republic no-go re-opens the plan**;
- **M5b** (statement and file import) **is triggered at the first no-go**.

## 1. The reports

The V1 plan itself is not in this repository, so the list of seven comes from
the spike numbers (S1 to S7). The repository holds a report for five of them,
plus the Enable Banking study, which was written as task T3 of the contributor
plan and carries no S number.

| Spike | Subject | Report | Verdict, as the report states it |
|---|---|---|---|
| S1 | Trade Republic | [S1-trade-republic.md](S1-trade-republic.md) | **Go, with a daily re-authentication** (§ 0): login, 2FA, positions, history and quotes work with no anti-bot bypass; the session lasts about 24 h, then the connection owner has to sign in again. |
| S2 | Banque Populaire | [S2-banque-populaire.md](S2-banque-populaire.md) | **No-go under the current rule, with a conditional go that only the maintainer can open** (§ 0). Login, keypad, Sécur'Pass, accounts and transactions work; the `Unattended` criterion (AC3) fails. The maintainer opened the conditional go on 2026-12-08 ([ADR-0005](../adr/0005-unattended-trusted-device-relogin.md)). |
| S3 | — | **missing** | No report in the repository carries this number. |
| S4 | — | **missing** | No report in the repository carries this number. |
| S5 | One SQLx store for PostgreSQL and SQLite | [S5-sqlx-dual-backend.md](S5-sqlx-dual-backend.md) | **Go for A1** (one generic `Store`); plan B (SeaORM) is not needed. |
| S6 | rmcp + Axum (MCP) | [S6-rmcp.md](S6-rmcp.md) | **Go** (§ 0). Open for the product: bearer gate versus OAuth (§ 4.1), sessions held in memory (§ 4.2). |
| S7 | Tauri 2 desktop transport | [S7-tauri.md](S7-tauri.md) | **No overall go/no-go line.** Transport T1 passes on Windows and macOS and is kept (§ 8.1); a desktop session without cookies is demonstrated in-process but not wired to the UI; the Enable Banking callback is **not resolved** and goes to ADR-0004 (§ 8.6). |
| — (T3) | Enable Banking | [enable-banking.md](enable-banking.md) | **Viable as an alternative source for a person syncing their own accounts**, free, no contract; **not**, under the free terms, a drop-in for the household model (§ 0, § 3.4). |

**Two of the seven are missing.** S3 and S4 have no report under those numbers.
Two documents are close to the remaining questions, but neither is an S report
with a decision:

- [La Banque Postale protocol](../connectors/banque-postale/protocol.md) (task
  T1) describes the login, the push approval and the data pages, and says its
  browser login path was live-validated by its author while "the maintainer's
  live run is still pending". It gives **no go/no-go**, so La Banque Postale has
  **no verdict** in this synthesis.
- The Enable Banking study (T3), in the table above.

Whether these two documents stand for S3 and S4, or whether S3 and S4 are other
studies still to write, is a question for the maintainer: this synthesis does
not assign them a number or a verdict they do not state.

## 2. Go/no-go per bank

| Bank | Direct connector | Enable Banking | Decision |
|---|---|---|---|
| Trade Republic | **Go**, re-authentication about every 24 h (S1) | Coverage row **[to confirm]**; the integration returns no label and, inferred, no positions ([enable-banking.md § 5](enable-banking.md)) | **Go.** The plan is not re-opened. |
| Banque Populaire | Works for user-initiated syncs; **AC3 not met under the ADR-0001 rule** (S2) | Covered: regional brands read as integrated ([enable-banking.md § 5](enable-banking.md)) | **Conditional go** (§ 3, decision 1): rule amended by [ADR-0005](../adr/0005-unattended-trusted-device-relogin.md) on 2026-12-08; enabled in a release only once S2's three conditions are proven. |
| La Banque Postale | Protocol documented (T1), **no go/no-go report** | Coverage row **[to confirm]** ([enable-banking.md § 10](enable-banking.md), item 11) | **Open — no report.** |

## 3. Open decisions

These are listed as each report handed them over. Decision 1 has been taken;
the others are still open.

1. **Banque Populaire: keep the `Unattended` rule, or amend it by ADR**
   ([S2 § 0, § 6](S2-banque-populaire.md)). **Taken on 2026-12-08: the rule
   is amended** by [ADR-0005](../adr/0005-unattended-trusted-device-relogin.md).
   - A scheduled sync may log in again with the password, with no second
     factor, only on a device the bank already trusts, for a connection whose
     owner opted in. The password is sealed by `solde-secrets` under its own
     AAD domain, never reaches the API or MCP, and is erased in the cases
     listed in [ADR-0005 § 4](../adr/0005-unattended-trusted-device-relogin.md#4-custody-of-the-password).
     If the bank announces a second factor, the unattended run stops before
     the password, the job waits for the owner and the owner is notified.
   - This is a **conditional go**: no release enables it before the probe
     proves three facts (a second factor is announced before the password;
     keypad images are stable per digit; device trust lasts long enough),
     [ADR-0005 § 5](../adr/0005-unattended-trusted-device-relogin.md#5-activation-the-three-conditions-of-the-conditional-go).
   - The waiver drafted for the other outcome is dropped from
     [`waivers.md`](../release/waivers.md). It comes back only if condition 1
     or 2 fails, or condition 3 if the maintainer judges the device trust too
     short; then Banque Populaire users get automatic syncs through
     Enable Banking and M5b is triggered for them.
2. **M5b trigger.** M1's rule triggers M5b at the first no-go. No no-go is
   final yet: S1 is a go, and decision 1 gave S2 a conditional go. M5b is
   therefore **not triggered yet**; it is triggered if condition 1 or 2 of
   ADR-0005 fails for Banque Populaire (or condition 3, if the maintainer
   judges the device trust too short), or by a future no-go for La Banque
   Postale.
3. **La Banque Postale.** No go/no-go report exists. The maintainer's live run
   of the protocol is pending.
4. **S3 and S4.** Two of the seven reports are missing (§ 1).
5. **Enable Banking for a household.** One application per adult, and joint
   accounts, need a written answer from Enable Banking before M3f
   ([enable-banking.md § 3.4, § 9](enable-banking.md)).
6. **Desktop.** The desktop session without cookies and the Enable Banking
   callback (local TLS listener or hosted relay) go to ADR-0004
   ([S7 § 8](S7-tauri.md)).
7. **MCP authentication.** Bearer gate or OAuth 2.1, and in-memory sessions,
   before M3b ([S6 § 4](S6-rmcp.md)).

## 4. What the go verdicts still carry

A go is not the end of the list. The reports keep these conditions next to
their verdict:

- **Trade Republic** ([S1 § 5, § 6](S1-trade-republic.md)): scheduled syncs
  run inside the ~24 h window, and the plan needs a "needs user action" state
  after it. If Trade Republic starts requiring a WAF token, the answer is not
  an anti-bot bypass: the direct connector stops being viable, which is the
  no-go that re-opens the plan and triggers M5b.
- **Storage** ([S5](S5-sqlx-dual-backend.md)): per-backend differences stay in
  `crates/storage/src/overrides.rs`.
- **MCP** ([S6 § 6](S6-rmcp.md)): `Origin` is defence in depth, not
  authentication; browser clients are a separate decision.
