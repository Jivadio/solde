# Changelog

All notable changes to this project are documented in this file. The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [0.4.0](https://github.com/Jivadio/solde/compare/v0.3.0...v0.4.0) (2026-12-10)


### Features

* **budgets:** add recurring monthly budgets ([#123](https://github.com/Jivadio/solde/issues/123)) ([f788d59](https://github.com/Jivadio/solde/commit/f788d592a4d7ac55ad35ec4e74017ee8a5647222))
* **categorization:** add rules from real transactions ([#49](https://github.com/Jivadio/solde/issues/49)) ([#120](https://github.com/Jivadio/solde/issues/120)) ([296d949](https://github.com/Jivadio/solde/commit/296d94947824c74a450810c2bcd4f8c0bd8c635e))
* **connections:** declare connector setup flows ([#132](https://github.com/Jivadio/solde/issues/132)) ([e4061ed](https://github.com/Jivadio/solde/commit/e4061ed6cced35e58fa1125e94951ecdf5cb99ba))
* **connectors:** add the Banque Populaire connector and unattended re-login ([#127](https://github.com/Jivadio/solde/issues/127)) ([f577542](https://github.com/Jivadio/solde/commit/f5775425b34b95b81b3058fd89af445c123574b4))
* **connectors:** add the Trade Republic connector and portfolio valuation ([#128](https://github.com/Jivadio/solde/issues/128)) ([8e3bab5](https://github.com/Jivadio/solde/commit/8e3bab52c6db9ac019f6d38333c3970acc8435fc)), closes [#55](https://github.com/Jivadio/solde/issues/55)
* flat household and personal budget categories ([#119](https://github.com/Jivadio/solde/issues/119)) ([784b848](https://github.com/Jivadio/solde/commit/784b848a4e4069c2399af88f28e08b37d473c8e6))
* **storage:** detect internal transfers without leaking the hidden side ([#122](https://github.com/Jivadio/solde/issues/122)) ([f1791f7](https://github.com/Jivadio/solde/commit/f1791f7ce8f607279f09fbfbbd6ba07d99df9c3a))
* **transactions:** list every visible transaction with filters ([#124](https://github.com/Jivadio/solde/issues/124)) ([725f4d5](https://github.com/Jivadio/solde/commit/725f4d539d214a6eb957c2d01c7f57d3042f57d1))

## [0.3.0](https://github.com/Jivadio/solde/compare/v0.1.0...v0.3.0) (2026-12-04)


### Features

* **api:** connections, sync jobs, 2FA challenges and SSE events ([#101](https://github.com/Jivadio/solde/issues/101)) ([d26440e](https://github.com/Jivadio/solde/commit/d26440ebaedfacda6d1dd63f2817a41bdded30dc))
* **connections:** pick the Enable Banking bank and its PEM file ([#114](https://github.com/Jivadio/solde/issues/114)) ([6ab4369](https://github.com/Jivadio/solde/commit/6ab4369bc3c02a7df71d25cde8eceea9b4d50b15))
* **connections:** pick the Enable Banking bank and PEM file ([ae31236](https://github.com/Jivadio/solde/commit/ae312362eebf8a8db6016c7604bb643ef4b8aea7))
* **connections:** pick the Enable Banking bank and PEM file ([6ab4369](https://github.com/Jivadio/solde/commit/6ab4369bc3c02a7df71d25cde8eceea9b4d50b15))
* **connections:** reuse one Enable Banking application across banks ([#115](https://github.com/Jivadio/solde/issues/115)) ([415c9e5](https://github.com/Jivadio/solde/commit/415c9e5a4985fd5641c9e9482991319fc57da458))
* **connections:** show bank consent renewal notices ([#107](https://github.com/Jivadio/solde/issues/107)) ([2a19102](https://github.com/Jivadio/solde/commit/2a19102a8efa832b41b201ecd415889cc9fd5e81))
* **connector-sdk:** add the live WsClient backend and WebSocket fixtures ([#87](https://github.com/Jivadio/solde/issues/87)) ([899af46](https://github.com/Jivadio/solde/commit/899af46d2c55962ebb3290224b601d4041404936))
* **connectors:** add the Enable Banking connector ([#105](https://github.com/Jivadio/solde/issues/105)) ([3b45a1d](https://github.com/Jivadio/solde/commit/3b45a1dd70cde1cc457ba7ca7254dc7b322758e1))
* **connectors:** count the OTP requests a login sends ([#96](https://github.com/Jivadio/solde/issues/96)) ([deddd10](https://github.com/Jivadio/solde/commit/deddd105cb5fa1c2291606b0d2a5a0f6837848fb))
* **connectors:** sign requests with a key the connector never sees ([#99](https://github.com/Jivadio/solde/issues/99)) ([adef0b7](https://github.com/Jivadio/solde/commit/adef0b757e0dc248f53011542a8bdf3719f3c7e4))
* **deploy:** serve Solde over HTTPS with Caddy ([#109](https://github.com/Jivadio/solde/issues/109)) ([dae6dcd](https://github.com/Jivadio/solde/commit/dae6dcdbedbe35bba54805425cb1cbc1c73b4eb0))
* **secrets:** add key rotation flow, tamper tests and canary checks ([#90](https://github.com/Jivadio/solde/issues/90)) ([fb25ef9](https://github.com/Jivadio/solde/commit/fb25ef9173ed39eeeccda89e18875e83283b8085))
* **secrets:** add the key rotation flow, tamper tests and canary checks ([fb25ef9](https://github.com/Jivadio/solde/commit/fb25ef9173ed39eeeccda89e18875e83283b8085)), closes [#40](https://github.com/Jivadio/solde/issues/40)
* **spike:** add the Tauri 2 desktop transport probe (S7) ([#88](https://github.com/Jivadio/solde/issues/88)) ([1f9c1ed](https://github.com/Jivadio/solde/commit/1f9c1edde7a0772f81889c9edd82683c77948d45))
* **sync:** add source choice and deterministic dedup at a source switch ([#92](https://github.com/Jivadio/solde/issues/92)) ([fd4aeb0](https://github.com/Jivadio/solde/commit/fd4aeb016ef5e5a3b023b6224f702d8ad53d0392)), closes [#42](https://github.com/Jivadio/solde/issues/42)
* **sync:** add the pending-claim flow for shared IBANs ([#95](https://github.com/Jivadio/solde/issues/95)) ([7076ed7](https://github.com/Jivadio/solde/commit/7076ed785069d0731f2547084735bc71a7381e7d))
* **sync:** receive bank consent redirects ([#103](https://github.com/Jivadio/solde/issues/103)) ([f0912ff](https://github.com/Jivadio/solde/commit/f0912ffc39eb022b8906d93659e7dbb06603b17f))
* **sync:** run sync jobs with leases, retries and idempotent ingestion ([#93](https://github.com/Jivadio/solde/issues/93)) ([6a8847f](https://github.com/Jivadio/solde/commit/6a8847fc2ce65656761460c107a1424f9e46bd78))
* **sync:** store the consent expiry the bank announces ([#102](https://github.com/Jivadio/solde/issues/102)) ([07dbcfc](https://github.com/Jivadio/solde/commit/07dbcfc6fb413b8a9910d97667c942de9e19dad4))
* **web:** connections page, 2FA modal and action-required banners ([#106](https://github.com/Jivadio/solde/issues/106)) ([c5aacf8](https://github.com/Jivadio/solde/commit/c5aacf87c87c0ea8bfbb212b0a2fed4a96e5fc94)), closes [#46](https://github.com/Jivadio/solde/issues/46)


### Bug Fixes

* **connectors:** align Enable Banking with the live API ([#108](https://github.com/Jivadio/solde/issues/108)) ([9035612](https://github.com/Jivadio/solde/commit/9035612217936da1e335e768c6cb8545b4c227e2))
* **spike:** keep the Banque Populaire state directory private ([#84](https://github.com/Jivadio/solde/issues/84)) ([7c9b9c3](https://github.com/Jivadio/solde/commit/7c9b9c3c9c68ee508c90ea0de9519cde20f98729))
* **spike:** keep the Trade Republic state directory private ([#85](https://github.com/Jivadio/solde/issues/85)) ([98ac987](https://github.com/Jivadio/solde/commit/98ac9870bda5500ff7cf711971039d07cc7016ae))
* **sync:** keep a consent redirect across an earlier challenge ([#104](https://github.com/Jivadio/solde/issues/104)) ([a9c9612](https://github.com/Jivadio/solde/commit/a9c9612be545b5b03043cb4daeb8e2e6a0d9527f))
* **web:** apply the M3 design pass to the bank screens ([#116](https://github.com/Jivadio/solde/issues/116)) ([7643654](https://github.com/Jivadio/solde/commit/7643654c1e038fb307d9d54d2fd5bf0d607c3918))


### Miscellaneous Chores

* release 0.3.0 ([#117](https://github.com/Jivadio/solde/issues/117)) ([c8c4ebd](https://github.com/Jivadio/solde/commit/c8c4ebd4a3dd8e1ea51581d664f5efdecee9df22))

## 0.1.0 (2026-12-01)


### Features

* add a container healthcheck and publish the image on release (M2) ([#22](https://github.com/Jivadio/solde/issues/22)) ([6daee69](https://github.com/Jivadio/solde/commit/6daee69b38b056237d9c98c11db35c9622961e3d))
* **api:** add the /api/v1 REST API and wire the server (M2b) ([#17](https://github.com/Jivadio/solde/issues/17)) ([65b1027](https://github.com/Jivadio/solde/commit/65b102763d33585862c4535d6ed98b7c5a873dd9))
* **browser-helper:** add the local browser-helper service (T4) ([#13](https://github.com/Jivadio/solde/issues/13)) ([ec14d89](https://github.com/Jivadio/solde/commit/ec14d8975f2f2b00fd8465fcf56dc69fb5a04424))
* **connector-sdk:** add WsClient (trait, scripted fake, docs) ([#27](https://github.com/Jivadio/solde/issues/27)) ([b1646b0](https://github.com/Jivadio/solde/commit/b1646b0298ad7b2d67d8d75fdc9a275f11553ea5))
* **connector-sdk:** add WsClient trait, scripted test backend and docs ([b1646b0](https://github.com/Jivadio/solde/commit/b1646b0298ad7b2d67d8d75fdc9a275f11553ea5))
* **connectors:** add the connector SDK and fake-bank reference connector ([#9](https://github.com/Jivadio/solde/issues/9)) ([aa76790](https://github.com/Jivadio/solde/commit/aa76790dca155376511c9e44d81bbda14b4abf0b))
* **core-domain:** add household domain model, Money and permissions (M2a) ([#14](https://github.com/Jivadio/solde/issues/14)) ([9965338](https://github.com/Jivadio/solde/commit/99653380525406a38f54339be325a0067fdb6590))
* **docker:** ship the web app in the image and add compose e2e (M2b) ([#19](https://github.com/Jivadio/solde/issues/19)) ([5be9401](https://github.com/Jivadio/solde/commit/5be94019dd2f02aba1b1d9f2065b095f800efc7e))
* edit accounts, revoke invitations and warn about insecure cookies (M2) ([#24](https://github.com/Jivadio/solde/issues/24)) ([4d7cff0](https://github.com/Jivadio/solde/commit/4d7cff0209e16cb6758bf089c56e8a746c696541))
* project foundation (milestone 0) ([#1](https://github.com/Jivadio/solde/issues/1)) ([9479306](https://github.com/Jivadio/solde/commit/9479306c73414607540a98f6c012845d50f7e2e4))
* rename the project to Solde and add the Ledger design system ([#4](https://github.com/Jivadio/solde/issues/4)) ([1f1590b](https://github.com/Jivadio/solde/commit/1f1590ba190982c66984c49840be11977be8d7ad))
* **secrets:** add Vault seal/unseal and the sync-facade trigger/intake contract (M3a) ([#21](https://github.com/Jivadio/solde/issues/21)) ([babeb9a](https://github.com/Jivadio/solde/commit/babeb9a17285271bbfc24929e60cf8dbe43f2833))
* **services:** add household use cases behind visible_account_ids (M2b) ([#16](https://github.com/Jivadio/solde/issues/16)) ([2568677](https://github.com/Jivadio/solde/commit/256867782130e9108105ad90825fdb26dbc71cd8))
* **storage:** add the dual-backend SQLx store and M2 schema (M2b) ([#15](https://github.com/Jivadio/solde/issues/15)) ([f76d725](https://github.com/Jivadio/solde/commit/f76d7254532072afc6aac96793d185645e1d6735))
* **web:** add setup, sign-in, accounts and sharing screens (M2b) ([#18](https://github.com/Jivadio/solde/issues/18)) ([ff6def3](https://github.com/Jivadio/solde/commit/ff6def347efd2b9416c316eb04eb54ebcba8babe))
* **web:** add the app shell, overview and dialog-based forms (M2 design pass) ([#20](https://github.com/Jivadio/solde/issues/20)) ([906dbd2](https://github.com/Jivadio/solde/commit/906dbd2d134d07f23db19debcf7f2b0054019a2f))


### Bug Fixes

* **deps:** unblock deny/audit (url 2.5.9, chrono unmaintained notices) ([#25](https://github.com/Jivadio/solde/issues/25)) ([5aa1d27](https://github.com/Jivadio/solde/commit/5aa1d27d2cf59067fc17f5079a592afaa11bf261))
* **release:** bump every workspace crate in Cargo.lock ([#7](https://github.com/Jivadio/solde/issues/7)) ([5fa234f](https://github.com/Jivadio/solde/commit/5fa234fb3aa562ff6fff04cde5111516ed29d205))
* **release:** start releases at 0.1.0 ([#3](https://github.com/Jivadio/solde/issues/3)) ([040261f](https://github.com/Jivadio/solde/commit/040261f1227787d7bb9ee136eaf73d10e997d1e1))
* **storage:** check permissions and duplicates atomically with their writes ([#23](https://github.com/Jivadio/solde/issues/23)) ([ad4fc5c](https://github.com/Jivadio/solde/commit/ad4fc5c650c8bc407fb6b69ae8a7285fc23b526e))

## [Unreleased]

### Added

- Repository bootstrap: governance files, issue and PR templates, contribution guidelines.
