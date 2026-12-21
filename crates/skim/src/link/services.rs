//! Services of a workspace (src/link/services.ts).

use indexmap::IndexMap;

use super::catalog::CatalogComponent;
use crate::workspace::Workspace;
use skim_core::js;
use skim_core::model::ServiceFact;

/// Files that make their directory a service of its own inside a project.
const SERVICE_MANIFESTS: &[&str] = &["package.json", "go.mod", "pyproject.toml"];
const ROOT_SERVICE: &str = "(root)";

/// Each project, plus each directory inside one holding a service manifest or a catalog Component; named by the
/// Component's metadata.name when no other service has it, else by its project or logical directory.
pub fn discover_services(
    ws: &Workspace,
    files: &[String],
    components: &[CatalogComponent],
    warn: &mut dyn FnMut(String),
) -> Vec<ServiceFact> {
    let present: std::collections::HashSet<&str> = files.iter().map(String::as_str).collect();
    // dir -> (service, index of the component that described it)
    let mut out: IndexMap<String, (ServiceFact, Option<usize>)> = IndexMap::new();
    for p in &ws.projects {
        let manifest = SERVICE_MANIFESTS
            .iter()
            .map(|m| format!("{}{m}", p.prefix))
            .find(|m| present.contains(m.as_str()))
            .unwrap_or_default();
        let name = if p.name.is_empty() {
            ROOT_SERVICE.to_string()
        } else {
            p.name.clone()
        };
        out.insert(
            p.prefix.clone(),
            (
                ServiceFact {
                    name,
                    dir: p.prefix.clone(),
                    manifest,
                    component: None,
                },
                None,
            ),
        );
    }
    for f in files {
        let Some(slash) = f.rfind('/') else { continue };
        if !SERVICE_MANIFESTS.contains(&&f[slash + 1..]) {
            continue;
        }
        let dir = &f[..=slash];
        if out.contains_key(dir) {
            continue;
        }
        out.insert(
            dir.to_string(),
            (
                ServiceFact {
                    name: dir[..dir.len() - 1].to_string(),
                    dir: dir.to_string(),
                    manifest: f.clone(),
                    component: None,
                },
                None,
            ),
        );
    }
    for (i, c) in components.iter().enumerate() {
        let existing = out.get(&c.dir);
        if let Some((s, _)) = existing
            && let Some(ec) = &s.component
        {
            warn(format!(
                "catalog: {}:{}: Component {} skipped; {}:{} already describes this directory",
                c.component.provenance.file,
                c.component.provenance.start_line,
                c.name,
                ec.provenance.file,
                ec.provenance.start_line
            ));
            continue;
        }
        let name = existing
            .map(|(s, _)| s.name.clone())
            .unwrap_or_else(|| js::slice_utf16(&c.dir, 0, js::utf16_len(&c.dir).saturating_sub(1)));
        let manifest = existing
            .map(|(s, _)| s.manifest.clone())
            .unwrap_or_default();
        out.insert(
            c.dir.clone(),
            (
                ServiceFact {
                    name,
                    dir: c.dir.clone(),
                    manifest,
                    component: Some(c.component.clone()),
                },
                Some(i),
            ),
        );
    }
    // Component names replace directory names in directory order; a name already in use keeps the directory name
    for (i, c) in components.iter().enumerate() {
        let (s, by) = &out[&c.dir];
        if *by != Some(i) || s.name == c.name {
            continue;
        }
        if out.values().any(|(o, _)| o.name == c.name) {
            warn(format!(
                "catalog: {}:{}: Component name {} is already a service name; the service keeps the name {}",
                c.component.provenance.file, c.component.provenance.start_line, c.name, s.name
            ));
        } else {
            out.get_mut(&c.dir).unwrap().0.name = c.name.clone();
        }
    }
    let mut v: Vec<ServiceFact> = out.into_values().map(|(s, _)| s).collect();
    v.sort_by(|a, b| js::cmp_utf16(&a.name, &b.name));
    v
}

/// The service owning a logical path: the one with the longest directory prefix.
pub fn service_of<'a>(services: &'a [ServiceFact], file: &str) -> Result<&'a ServiceFact, String> {
    let mut best: Option<&ServiceFact> = None;
    for s in services {
        if file.starts_with(&s.dir)
            && best.is_none_or(|b| js::utf16_len(&s.dir) > js::utf16_len(&b.dir))
        {
            best = Some(s);
        }
    }
    best.ok_or_else(|| format!("no service owns {file}"))
}
