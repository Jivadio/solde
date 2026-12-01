// SPDX-License-Identifier: AGPL-3.0-or-later
//! `cargo xtask check-deps`: enforces the crate dependency rules
//! (see AGENTS.md, "Architecture rules").
//!
//! Rules, evaluated on `cargo metadata` output:
//! 1. every workspace member is declared in [`ALLOWED_EDGES`], and each of its
//!    direct workspace dependencies is listed there;
//! 2. the [`FORBIDDEN`] edges do not exist in the TRANSITIVE closure;
//! 3. every bank connector crate (`solde-connector-*` except the SDK) declares
//!    as DIRECT dependencies (normal, build or dev) only connector crates and
//!    third-party crates listed in `crates/connectors/allowed-deps.toml`.
//!    `solde-connector-sdk` is the trusted boundary: what it, or an allowed
//!    crate, pulls in transitively is reviewed through that crate (cargo vet,
//!    cargo deny) and is not restricted here. So a bank crate cannot add
//!    `reqwest` itself, while the SDK uses it to implement `HttpClient`.
//!
//! 4. bank connector crates pass the guardrails of [`crate::connector_lint`]
//!    (no build script, no lint opt-outs, no `std::process`/`std::env`...).
//!
//! 5. the `solde-sync-facade` features each dependent reaches stay within
//!    [`FACADE_FEATURE_POLICY`]. They come from `cargo tree -p <crate>
//!    --all-features`, i.e. cargo's own resolution, so a feature turned on
//!    through another crate, `[workspace.dependencies]`, `default-features`,
//!    a rename, a target table or a `[features]` alias is seen. In particular
//!    `solde-mcp` stays trigger-only.
//!
//! The closure of a crate includes its own dev-dependencies, then follows only
//! normal and build dependencies (dev-dependencies of dependencies are never
//! compiled into it).

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use anyhow::Context as _;
use cargo_metadata::{CargoOpt, DependencyKind, MetadataCommand};
use serde::Deserialize;

const CONNECTOR_PREFIX: &str = "solde-connector-";

/// The connector SDK: trusted boundary, exempt from rule 3.
const CONNECTOR_SDK: &str = "solde-connector-sdk";

/// Direct workspace dependencies each workspace crate may declare.
const ALLOWED_EDGES: &[(&str, &[&str])] = &[
    ("solde-core-domain", &[]),
    ("solde-storage", &["solde-core-domain"]),
    ("solde-categorization", &["solde-core-domain"]),
    ("solde-analytics", &["solde-core-domain"]),
    ("solde-pricing", &["solde-core-domain"]),
    ("solde-secrets", &[]),
    (
        "solde-services",
        &[
            "solde-core-domain",
            "solde-storage",
            "solde-categorization",
            "solde-analytics",
            "solde-pricing",
        ],
    ),
    (
        "solde-sync-facade",
        &["solde-services", "solde-core-domain"],
    ),
    (
        "solde-api",
        &["solde-sync-facade", "solde-services", "solde-core-domain"],
    ),
    (
        "solde-mcp",
        &["solde-sync-facade", "solde-services", "solde-core-domain"],
    ),
    (
        "solde-sync",
        &[
            "solde-sync-facade",
            "solde-services",
            "solde-secrets",
            "solde-connector-registry",
            "solde-connector-sdk",
            // Dev-dependency only: tests replay the reference connector.
            "solde-connector-fake-bank",
            "solde-pricing",
            "solde-core-domain",
        ],
    ),
    ("solde-connector-sdk", &[]),
    (
        "solde-connector-registry",
        &[
            "solde-connector-sdk",
            "solde-connector-fake-bank",
            "solde-connector-enable-banking",
            "solde-connector-trade-republic",
            "solde-connector-banque-populaire",
            "solde-connector-banque-postale",
        ],
    ),
    ("solde-connector-fake-bank", &["solde-connector-sdk"]),
    ("solde-connector-enable-banking", &["solde-connector-sdk"]),
    ("solde-connector-trade-republic", &["solde-connector-sdk"]),
    ("solde-connector-banque-populaire", &["solde-connector-sdk"]),
    ("solde-connector-banque-postale", &["solde-connector-sdk"]),
    (
        "solde-server",
        &["solde-api", "solde-mcp", "solde-services", "solde-sync"],
    ),
    ("xtask", &[]),
];

/// `(from, to)`: `from` must never reach `to`, even transitively.
/// `"<connectors>"` stands for every `solde-connector-*` crate.
const FORBIDDEN: &[(&[&str], &[&str])] = &[
    (
        &[
            "solde-api",
            "solde-mcp",
            "solde-services",
            "solde-pricing",
            "solde-analytics",
        ],
        &["solde-secrets"],
    ),
    (&["solde-api", "solde-mcp"], &["solde-sync"]),
    (&["<connectors>"], &["solde-core-domain", "solde-storage"]),
];

/// A dependency graph keyed by package name.
#[derive(Debug, Default, Clone)]
pub struct Graph {
    /// Workspace member names.
    pub members: BTreeSet<String>,
    /// `name -> [(dependency name, is_dev_only)]`.
    pub deps: BTreeMap<String, Vec<(String, bool)>>,
}

impl Graph {
    fn add_edge(&mut self, from: &str, to: &str, dev_only: bool) {
        self.deps
            .entry(from.to_owned())
            .or_default()
            .push((to.to_owned(), dev_only));
    }

    /// Transitive closure of `root` (root's dev-dependencies included).
    fn closure(&self, root: &str) -> BTreeSet<String> {
        let mut seen = BTreeSet::new();
        let mut stack: Vec<String> = self
            .deps
            .get(root)
            .into_iter()
            .flatten()
            .map(|(d, _)| d.clone())
            .collect();
        while let Some(name) = stack.pop() {
            if !seen.insert(name.clone()) {
                continue;
            }
            for (dep, dev_only) in self.deps.get(&name).into_iter().flatten() {
                if !dev_only && !seen.contains(dep) {
                    stack.push(dep.clone());
                }
            }
        }
        seen
    }
}

fn is_connector(name: &str) -> bool {
    name.starts_with(CONNECTOR_PREFIX)
}

fn expand(group: &[&str], members: &BTreeSet<String>) -> Vec<String> {
    group
        .iter()
        .flat_map(|g| {
            if *g == "<connectors>" {
                members
                    .iter()
                    .filter(|m| is_connector(m))
                    .cloned()
                    .collect()
            } else {
                vec![(*g).to_owned()]
            }
        })
        .collect()
}

/// Returns every rule violation found in `graph` (empty = OK).
pub fn check(graph: &Graph, connector_allowed_external: &BTreeSet<String>) -> Vec<String> {
    let mut violations = Vec::new();
    let allowed: BTreeMap<&str, &[&str]> = ALLOWED_EDGES.iter().copied().collect();

    // Rule 1: declared crates, allowed direct workspace edges.
    for member in &graph.members {
        let Some(allowed_deps) = allowed.get(member.as_str()) else {
            violations.push(format!(
                "{member}: not declared in xtask check-deps ALLOWED_EDGES (add it to the table and to AGENTS.md)"
            ));
            continue;
        };
        for (dep, _) in graph.deps.get(member).into_iter().flatten() {
            if graph.members.contains(dep) && !allowed_deps.contains(&dep.as_str()) {
                violations.push(format!(
                    "{member} -> {dep}: direct workspace edge not allowed (see AGENTS.md, Architecture rules)"
                ));
            }
        }
    }

    // Rule 2: forbidden transitive edges.
    for (from_group, to_group) in FORBIDDEN {
        for from in expand(from_group, &graph.members) {
            if !graph.members.contains(&from) {
                continue;
            }
            let closure = graph.closure(&from);
            for to in expand(to_group, &graph.members) {
                if closure.contains(&to) {
                    violations.push(format!(
                        "{from} ->* {to}: forbidden transitive dependency (see AGENTS.md, Architecture rules)"
                    ));
                }
            }
        }
    }

    // Rule 3: bank connectors' direct dependencies limited to connector
    // crates + allowed-deps.toml. The SDK is the trusted boundary.
    for connector in graph
        .members
        .iter()
        .filter(|m| is_connector(m) && *m != CONNECTOR_SDK)
    {
        let direct: BTreeSet<&String> = graph
            .deps
            .get(connector)
            .into_iter()
            .flatten()
            .map(|(d, _)| d)
            .collect();
        for dep in direct {
            let ok = if graph.members.contains(dep) {
                is_connector(dep)
            } else {
                connector_allowed_external.contains(dep)
            };
            if !ok {
                violations.push(format!(
                    "{connector} -> {dep}: direct dependency not allowed for connectors (use the SDK, or see crates/connectors/allowed-deps.toml)"
                ));
            }
        }
    }

    violations
}

/// `solde-sync-facade` features each dependent crate may reach: the
/// dependent package name and its allowed features.
///
/// `solde-mcp` is trigger-only by policy: the MCP server may start a sync
/// and read its status, but must never see credentials or challenges. `api`
/// and `sync` may additionally enable `intake` (wired in M3b).
const FACADE_FEATURE_POLICY: &[(&str, &[&str])] = &[
    ("solde-api", &["trigger", "intake"]),
    ("solde-mcp", &["trigger"]),
    ("solde-sync", &["trigger", "intake"]),
];

/// Features of `solde-sync-facade` as cargo resolves them for `package`
/// alone (all of its own features on, every target, normal, build and dev
/// edges). This is cargo's own resolver, so it sees every path that turns a
/// feature on: the package's manifest, a crate it depends on, a
/// `[workspace.dependencies]` entry, `default-features`, renames and
/// `[features]` aliases. Unification with other workspace members is left
/// out on purpose: the question is what `package` reaches by itself.
fn facade_features_reached(
    manifest_path: &Path,
    package: &str,
) -> anyhow::Result<BTreeSet<String>> {
    let output =
        std::process::Command::new(std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into()))
            .args(["tree", "--manifest-path"])
            .arg(manifest_path)
            .args(["-p", package, "--all-features", "--target", "all"])
            .args([
                "-e",
                "normal,build,dev",
                "--prefix",
                "none",
                "-f",
                "{p}|{f}",
            ])
            .output()
            .context("cannot run cargo tree")?;
    anyhow::ensure!(
        output.status.success(),
        "cargo tree -p {package} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let text = String::from_utf8(output.stdout).context("cargo tree output is not UTF-8")?;
    let mut features = BTreeSet::new();
    for line in text.lines() {
        let Some((pkg, rest)) = line.split_once('|') else {
            continue;
        };
        if pkg.split_whitespace().next() != Some("solde-sync-facade") {
            continue;
        }
        let list = rest.split_whitespace().next().unwrap_or("");
        features.extend(
            list.split(',')
                .filter(|f| !f.is_empty() && *f != "default")
                .map(str::to_owned),
        );
    }
    Ok(features)
}

/// Checks rule 5: the `solde-sync-facade` features each dependent reaches
/// (through any path) stay within [`FACADE_FEATURE_POLICY`].
pub fn check_facade_feature_gates(root: &Path) -> anyhow::Result<Vec<String>> {
    let manifest_path = root.join("Cargo.toml");
    let mut violations = Vec::new();
    for (package, allowed) in FACADE_FEATURE_POLICY {
        for feature in facade_features_reached(&manifest_path, package)? {
            if !allowed.contains(&feature.as_str()) {
                violations.push(format!(
                    "{package}: reaches sync-facade feature \"{feature}\" (allowed: [{}]; mcp must stay trigger-only)",
                    allowed.join(", ")
                ));
            }
        }
    }
    Ok(violations)
}

/// Builds the graph of the current workspace from `cargo metadata`.
pub fn workspace_graph() -> anyhow::Result<Graph> {
    graph_for(None)
}

/// Builds the graph for the workspace at `manifest_path` (current one if `None`).
///
/// All features are enabled so that optional dependencies behind non-default
/// features are checked too.
fn graph_for(manifest_path: Option<&Path>) -> anyhow::Result<Graph> {
    let mut cmd = MetadataCommand::new();
    cmd.features(CargoOpt::AllFeatures);
    if let Some(path) = manifest_path {
        cmd.manifest_path(path);
    }
    let metadata = cmd.exec().context("cargo metadata failed")?;
    let names: BTreeMap<_, _> = metadata
        .packages
        .iter()
        .map(|p| (p.id.clone(), p.name.to_string()))
        .collect();
    let mut graph = Graph {
        members: metadata
            .workspace_members
            .iter()
            .filter_map(|id| names.get(id).cloned())
            .collect(),
        ..Graph::default()
    };
    let resolve = metadata
        .resolve
        .context("cargo metadata returned no resolve graph")?;
    for node in resolve.nodes {
        let from = names
            .get(&node.id)
            .with_context(|| format!("unknown package id {}", node.id))?;
        for dep in node.deps {
            let to = names
                .get(&dep.pkg)
                .with_context(|| format!("unknown package id {}", dep.pkg))?;
            if to == from {
                // A dev-dependency on itself only enables features (e.g. the
                // SDK's own tests use its `testkit` feature).
                continue;
            }
            let dev_only = !dep.dep_kinds.is_empty()
                && dep
                    .dep_kinds
                    .iter()
                    .all(|k| k.kind == DependencyKind::Development);
            graph.add_edge(from, to, dev_only);
        }
    }
    Ok(graph)
}

#[derive(Deserialize)]
struct AllowedDeps {
    allowed: BTreeSet<String>,
}

fn load_allowed_deps(workspace_root: &Path) -> anyhow::Result<BTreeSet<String>> {
    let path = workspace_root.join("crates/connectors/allowed-deps.toml");
    let text = std::fs::read_to_string(&path)
        .with_context(|| format!("cannot read {}", path.display()))?;
    let parsed: AllowedDeps =
        toml::from_str(&text).with_context(|| format!("invalid {}", path.display()))?;
    Ok(parsed.allowed)
}

pub fn workspace_root() -> &'static Path {
    // xtask lives at <root>/xtask.
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap_or_else(|| Path::new("."))
}

pub fn run() -> anyhow::Result<()> {
    let graph = workspace_graph()?;
    let allowed = load_allowed_deps(workspace_root())?;
    let mut violations = check(&graph, &allowed);
    violations.extend(check_facade_feature_gates(workspace_root())?);
    violations.extend(crate::connector_lint::check_workspace(workspace_root())?);
    if violations.is_empty() {
        println!(
            "check-deps: OK ({} workspace crates checked)",
            graph.members.len()
        );
        return Ok(());
    }
    for v in &violations {
        eprintln!("check-deps: {v}");
    }
    anyhow::bail!("{} dependency rule violation(s)", violations.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The graph exactly as allowed by the rules (one external crate on the server).
    fn reference_graph() -> Graph {
        let mut g = Graph::default();
        for (from, deps) in ALLOWED_EDGES {
            g.members.insert((*from).to_owned());
            for to in *deps {
                g.add_edge(from, to, false);
            }
        }
        g.add_edge("solde-server", "tokio", false);
        g
    }

    #[test]
    fn reference_graph_passes() {
        assert_eq!(
            check(&reference_graph(), &BTreeSet::new()),
            Vec::<String>::new()
        );
    }

    #[test]
    fn real_workspace_passes() {
        let graph = workspace_graph().unwrap();
        let allowed = load_allowed_deps(workspace_root()).unwrap();
        assert_eq!(check(&graph, &allowed), Vec::<String>::new());
    }

    #[test]
    fn real_api_and_mcp_reach_neither_secrets_nor_sync() {
        // Issue acceptance, stated directly on the real workspace graph
        // rather than through the rule table.
        let graph = workspace_graph().unwrap();
        for from in ["solde-api", "solde-mcp"] {
            let closure = graph.closure(from);
            assert!(
                closure.contains("solde-sync-facade"),
                "{from}: the graph does not look like the workspace"
            );
            for to in ["solde-secrets", "solde-sync"] {
                assert!(!closure.contains(to), "{from} reaches {to}");
            }
        }
    }

    #[test]
    fn transitive_sync_leak_through_the_facade_is_caught() {
        // sync-facade -> sync would hand api and mcp the engine, and with it
        // the vault.
        let mut g = reference_graph();
        g.add_edge("solde-sync-facade", "solde-sync", false);
        let v = check(&g, &BTreeSet::new());
        for from in ["solde-api", "solde-mcp"] {
            for to in ["solde-sync", "solde-secrets"] {
                assert!(
                    v.iter()
                        .any(|m| m.starts_with(&format!("{from} ->* {to}: forbidden"))),
                    "{from} -> {to}: {v:?}"
                );
            }
        }
    }

    #[test]
    fn api_to_secrets_fails() {
        let mut g = reference_graph();
        g.add_edge("solde-api", "solde-secrets", false);
        let v = check(&g, &BTreeSet::new());
        assert!(
            v.iter()
                .any(|m| m.starts_with("solde-api ->* solde-secrets: forbidden")),
            "{v:?}"
        );
        assert!(
            v.iter()
                .any(|m| m.starts_with("solde-api -> solde-secrets: direct")),
            "{v:?}"
        );
    }

    #[test]
    fn api_to_secrets_as_dev_dependency_fails() {
        let mut g = reference_graph();
        g.add_edge("solde-api", "solde-secrets", true);
        let v = check(&g, &BTreeSet::new());
        assert!(
            v.iter()
                .any(|m| m.starts_with("solde-api ->* solde-secrets")),
            "{v:?}"
        );
    }

    #[test]
    fn transitive_secrets_leak_is_caught() {
        // storage -> secrets is not a direct api edge, but api reaches it through
        // sync-facade -> services -> storage.
        let mut g = reference_graph();
        g.add_edge("solde-storage", "solde-secrets", false);
        let v = check(&g, &BTreeSet::new());
        for from in ["solde-api", "solde-mcp", "solde-services"] {
            assert!(
                v.iter()
                    .any(|m| m.starts_with(&format!("{from} ->* solde-secrets"))),
                "{from}: {v:?}"
            );
        }
    }

    #[test]
    fn transitive_through_external_crate_is_caught() {
        let mut g = reference_graph();
        g.add_edge("solde-pricing", "some-ext", false);
        g.add_edge("some-ext", "solde-secrets", false);
        let v = check(&g, &BTreeSet::new());
        assert!(
            v.iter()
                .any(|m| m.starts_with("solde-pricing ->* solde-secrets")),
            "{v:?}"
        );
    }

    #[test]
    fn api_to_sync_fails() {
        let mut g = reference_graph();
        g.add_edge("solde-mcp", "solde-sync", false);
        let v = check(&g, &BTreeSet::new());
        assert!(
            v.iter().any(|m| m.starts_with("solde-mcp ->* solde-sync:")),
            "{v:?}"
        );
    }

    #[test]
    fn connector_rules() {
        let mut g = reference_graph();
        g.add_edge("solde-connector-fake-bank", "solde-core-domain", false);
        let v = check(&g, &BTreeSet::new());
        assert!(
            v.iter().any(
                |m| m.starts_with("solde-connector-fake-bank ->* solde-core-domain: forbidden")
            ),
            "{v:?}"
        );
        // Even reached through the SDK, core-domain stays forbidden.
        let mut g = reference_graph();
        g.add_edge("solde-connector-sdk", "solde-core-domain", false);
        let v = check(&g, &BTreeSet::new());
        assert!(
            v.iter().any(|m| m
                .starts_with("solde-connector-banque-postale ->* solde-core-domain: forbidden")),
            "{v:?}"
        );
    }

    #[test]
    fn sdk_may_use_any_third_party_crate() {
        let mut g = reference_graph();
        g.add_edge("solde-connector-sdk", "reqwest", false);
        g.add_edge("reqwest", "hyper", false);
        assert_eq!(check(&g, &BTreeSet::new()), Vec::<String>::new());
    }

    #[test]
    fn bank_connector_adding_reqwest_directly_fails() {
        let mut g = reference_graph();
        g.add_edge("solde-connector-sdk", "reqwest", false);
        g.add_edge("solde-connector-banque-postale", "reqwest", false);
        let v = check(&g, &BTreeSet::new());
        assert_eq!(
            v,
            [
                "solde-connector-banque-postale -> reqwest: direct dependency not allowed for connectors (use the SDK, or see crates/connectors/allowed-deps.toml)"
            ]
        );
        // Also as a dev-dependency.
        let mut g = reference_graph();
        g.add_edge("solde-connector-fake-bank", "reqwest", true);
        assert!(
            check(&g, &BTreeSet::new())
                .iter()
                .any(|m| m.starts_with("solde-connector-fake-bank -> reqwest: direct")),
        );
    }

    #[test]
    fn allowed_crates_and_their_dependencies_pass() {
        let mut g = reference_graph();
        g.add_edge("solde-connector-fake-bank", "serde_json", false);
        g.add_edge("serde_json", "memchr", false);
        let v = check(&g, &BTreeSet::new());
        assert!(
            v.iter()
                .any(|m| m.starts_with("solde-connector-fake-bank -> serde_json: direct")),
            "{v:?}"
        );
        // Allow-listing the crate clears it; its own dependencies are trusted.
        let allowed: BTreeSet<String> = ["serde_json".to_owned()].into();
        assert_eq!(check(&g, &allowed), Vec::<String>::new());
    }

    #[test]
    fn optional_dependency_behind_feature_fails() {
        // A throwaway workspace where solde-api reaches solde-secrets only through an
        // optional dependency enabled by a non-default feature.
        let root =
            std::env::temp_dir().join(format!("solde-check-deps-feature-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for (dir, manifest) in [
            (
                "secrets",
                "[package]\nname = \"solde-secrets\"\nversion = \"0.0.0\"\nedition = \"2024\"\n",
            ),
            (
                "api",
                "[package]\nname = \"solde-api\"\nversion = \"0.0.0\"\nedition = \"2024\"\n\n\
                 [dependencies]\nsolde-secrets = { path = \"../secrets\", optional = true }\n\n\
                 [features]\ndefault = []\nleak = [\"dep:solde-secrets\"]\n",
            ),
        ] {
            std::fs::create_dir_all(root.join(dir).join("src")).unwrap();
            std::fs::write(root.join(dir).join("Cargo.toml"), manifest).unwrap();
            std::fs::write(root.join(dir).join("src/lib.rs"), "").unwrap();
        }
        std::fs::write(
            root.join("Cargo.toml"),
            "[workspace]\nresolver = \"3\"\nmembers = [\"api\", \"secrets\"]\n",
        )
        .unwrap();

        let graph = graph_for(Some(&root.join("Cargo.toml"))).unwrap();
        let v = check(&graph, &BTreeSet::new());
        std::fs::remove_dir_all(&root).unwrap();
        assert!(
            v.iter()
                .any(|m| m.starts_with("solde-api ->* solde-secrets: forbidden")),
            "{v:?}"
        );
    }

    #[test]
    fn undeclared_crate_fails() {
        let mut g = reference_graph();
        g.members.insert("solde-new".to_owned());
        let v = check(&g, &BTreeSet::new());
        assert!(
            v.iter().any(|m| m.starts_with("solde-new: not declared")),
            "{v:?}"
        );
    }

    /// Writes a throwaway workspace with a stub `solde-sync-facade` (features
    /// `trigger` and `intake`) and the given extra members: `(dir, manifest)`.
    /// Dependents are named like the real ones (`solde-api`, `solde-mcp`...).
    fn facade_workspace(members: &[(&str, &str)]) -> std::path::PathBuf {
        use std::sync::atomic::{AtomicU64, Ordering};
        static N: AtomicU64 = AtomicU64::new(0);
        let n = N.fetch_add(1, Ordering::SeqCst);
        let root = std::env::temp_dir().join(format!(
            "solde-facade-gates-{}-{n}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let _ = std::fs::remove_dir_all(&root);
        let facade = "[package]\nname = \"solde-sync-facade\"\nversion = \"0.0.0\"\nedition = \"2024\"\n\n\
                      [features]\ndefault = []\ntrigger = []\nintake = []\n";
        let mut all: Vec<(&str, &str)> = vec![("crates/sync-facade", facade)];
        all.extend_from_slice(members);
        let dirs: Vec<String> = all.iter().map(|(d, _)| format!("\"{d}\"")).collect();
        for (dir, manifest) in &all {
            std::fs::create_dir_all(root.join(dir).join("src")).unwrap();
            std::fs::write(root.join(dir).join("Cargo.toml"), manifest).unwrap();
            std::fs::write(root.join(dir).join("src/lib.rs"), "").unwrap();
        }
        std::fs::write(
            root.join("Cargo.toml"),
            format!(
                "[workspace]\nresolver = \"3\"\nmembers = [{}]\n",
                dirs.join(", ")
            ),
        )
        .unwrap();
        root
    }

    /// Manifest of a dependent crate; `extra` is appended verbatim.
    fn dependent(name: &str, facade_spec: &str, extra: &str) -> String {
        format!(
            "[package]\nname = \"{name}\"\nversion = \"0.0.0\"\nedition = \"2024\"\n\n\
             [dependencies]\nsolde-sync-facade = {facade_spec}\n{extra}"
        )
    }

    const FACADE_PATH: &str = "path = \"../sync-facade\"";

    fn gate_violations(members: &[(&str, &str)]) -> Vec<String> {
        let root = facade_workspace(members);
        let v = check_facade_feature_gates(&root).unwrap();
        std::fs::remove_dir_all(&root).unwrap();
        v
    }

    const MCP_VIOLATION: &str = "solde-mcp: reaches sync-facade feature \"intake\" (allowed: [trigger]; mcp must stay trigger-only)";

    fn three_crates(mcp: String) -> Vec<(&'static str, String)> {
        vec![
            (
                "crates/api",
                dependent(
                    "solde-api",
                    &format!("{{ {FACADE_PATH}, features = [\"trigger\", \"intake\"] }}"),
                    "",
                ),
            ),
            ("crates/mcp", mcp),
            (
                "crates/sync",
                dependent(
                    "solde-sync",
                    &format!("{{ {FACADE_PATH}, features = [\"trigger\", \"intake\"] }}"),
                    "",
                ),
            ),
        ]
    }

    fn run_gates(members: Vec<(&str, String)>) -> Vec<String> {
        let refs: Vec<(&str, &str)> = members.iter().map(|(d, m)| (*d, m.as_str())).collect();
        gate_violations(&refs)
    }

    #[test]
    fn facade_trigger_only_policy_passes() {
        let mcp = dependent(
            "solde-mcp",
            &format!("{{ {FACADE_PATH}, features = [\"trigger\"] }}"),
            "",
        );
        assert_eq!(run_gates(three_crates(mcp)), Vec::<String>::new());
    }

    #[test]
    fn facade_intake_on_mcp_fails() {
        let mcp = dependent(
            "solde-mcp",
            &format!("{{ {FACADE_PATH}, features = [\"intake\"] }}"),
            "",
        );
        assert!(
            run_gates(three_crates(mcp))
                .iter()
                .any(|m| m == MCP_VIOLATION)
        );
    }

    #[test]
    fn facade_intake_through_workspace_dependency_fails() {
        // The feature is added in `[workspace.dependencies]`, not in mcp's manifest.
        let mcp = dependent(
            "solde-mcp",
            "{ workspace = true, features = [\"trigger\"] }",
            "",
        );
        let members = three_crates(mcp);
        let root_extra = "\n[workspace.dependencies]\nsolde-sync-facade = { path = \"crates/sync-facade\", features = [\"intake\"] }\n";
        let refs: Vec<(&str, &str)> = members.iter().map(|(d, m)| (*d, m.as_str())).collect();
        let root = facade_workspace(&refs);
        let ws = root.join("Cargo.toml");
        let mut text = std::fs::read_to_string(&ws).unwrap();
        text.push_str(root_extra);
        std::fs::write(&ws, text).unwrap();
        let v = check_facade_feature_gates(&root).unwrap();
        std::fs::remove_dir_all(&root).unwrap();
        assert!(v.iter().any(|m| m == MCP_VIOLATION), "{v:?}");
    }

    #[test]
    fn facade_intake_through_another_crate_fails() {
        // mcp only asks for `trigger`, but depends on a crate that enables `intake`.
        let helper = dependent(
            "solde-helper",
            &format!("{{ {FACADE_PATH}, features = [\"intake\"] }}"),
            "",
        );
        let mcp = dependent(
            "solde-mcp",
            &format!("{{ {FACADE_PATH}, features = [\"trigger\"] }}"),
            "solde-helper = { path = \"../helper\" }\n",
        );
        let mut members = three_crates(mcp);
        members.push(("crates/helper", helper));
        assert!(run_gates(members).iter().any(|m| m == MCP_VIOLATION));
    }

    #[test]
    fn facade_target_gated_intake_on_mcp_fails() {
        let mcp = dependent(
            "solde-mcp",
            &format!("{{ {FACADE_PATH}, features = [\"trigger\"] }}"),
            &format!(
                "\n[target.'cfg(windows)'.dependencies]\nsolde-sync-facade = {{ {FACADE_PATH}, features = [\"intake\"] }}\n"
            ),
        );
        assert!(
            run_gates(three_crates(mcp))
                .iter()
                .any(|m| m == MCP_VIOLATION)
        );
    }

    #[test]
    fn facade_feature_alias_forwarding_intake_on_mcp_fails() {
        let mcp = dependent(
            "solde-mcp",
            &format!("{{ {FACADE_PATH}, features = [\"trigger\"] }}"),
            "\n[features]\nmcp = [\"wire\"]\nwire = [\"solde-sync-facade/intake\"]\n",
        );
        assert!(
            run_gates(three_crates(mcp))
                .iter()
                .any(|m| m == MCP_VIOLATION)
        );
    }

    #[test]
    fn facade_renamed_dependency_is_checked() {
        let mcp = format!(
            "[package]\nname = \"solde-mcp\"\nversion = \"0.0.0\"\nedition = \"2024\"\n\n\
             [dependencies]\nfacade = {{ package = \"solde-sync-facade\", {FACADE_PATH}, features = [\"intake\"] }}\n"
        );
        assert!(
            run_gates(three_crates(mcp))
                .iter()
                .any(|m| m == MCP_VIOLATION)
        );
    }

    #[test]
    fn facade_default_feature_intake_on_mcp_fails() {
        // `default-features` is on: a facade whose defaults include `intake` leaks it.
        let mcp = dependent("solde-mcp", &format!("{{ {FACADE_PATH} }}"), "");
        let members = three_crates(mcp);
        let refs: Vec<(&str, &str)> = members.iter().map(|(d, m)| (*d, m.as_str())).collect();
        let root = facade_workspace(&refs);
        let facade = root.join("crates/sync-facade/Cargo.toml");
        let text = std::fs::read_to_string(&facade)
            .unwrap()
            .replace("default = []", "default = [\"intake\"]");
        std::fs::write(&facade, text).unwrap();
        let v = check_facade_feature_gates(&root).unwrap();
        std::fs::remove_dir_all(&root).unwrap();
        assert!(v.iter().any(|m| m == MCP_VIOLATION), "{v:?}");
    }
}
