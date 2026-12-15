//! Direct effects of each symbol in a TS/JS file (src/extract/effects.ts): its external calls that the typed sink
//! catalog classifies, or custom rules from .skim-rules.yaml through the shared matcher.
use indexmap::IndexMap;

use super::calls::{CallExtractor, FileCalls};
use super::catalog::{SinkContext, Sinks, call_args, classify_call, ts_arg};
use super::program::Project;
use super::symbols::Checkers;
use super::util::{end, expression, range_of, skip_cast, start, text_of};
use crate::lang::catalog::{CallView, Catalog, match_effect};
use crate::lang::language_of;
use crate::model::{EffectFact, Provenance};
use crate::sort::sort_by;

pub struct FileEffects {
    pub effects: Vec<EffectFact>,
    /// A catalog method table matched an Object.prototype member: the reference wrote an effect without a kind,
    /// which the store refused.
    pub kindless: bool,
}

pub fn extract_effects(
    project: &Project,
    file: &str,
    calls: &FileCalls,
    extractor: &CallExtractor,
    cx: &Checkers,
    catalog: &Catalog,
) -> Result<FileEffects, String> {
    let sf = project.source_file(file)?;
    let ck = cx.of(file)?;
    let language = language_of(file)
        .and_then(|l| l.name())
        .expect("a project file has a language");
    let mut out: IndexMap<String, EffectFact> = IndexMap::new();
    let mut kindless = false;
    for site in &calls.calls {
        for target in &site.targets {
            let Some(ext) = &target.external else {
                continue;
            };
            let matches = match classify_call(&SinkContext {
                call: site.node,
                ext,
                ck,
                extractor,
            }) {
                Some(Sinks::PrototypeOp) => {
                    kindless = true;
                    continue;
                }
                Some(Sinks::Effects(m)) => Some(m),
                None => {
                    let callee = expression(site.node).expect("callee");
                    let receiver = (callee.kind() == tsrs_ast::Kind::PropertyAccessExpression)
                        .then(|| {
                            text_of(
                                sf,
                                skip_cast(callee.as_property_access_expression().expression),
                            )
                        });
                    let args: Vec<_> = call_args(site.node)
                        .into_iter()
                        .map(|a| ts_arg(a, ck))
                        .collect();
                    let modules = [ext.pkg.clone()];
                    match_effect(
                        catalog,
                        &CallView {
                            language,
                            callee: &ext.member,
                            receiver: receiver.as_deref(),
                            receiver_module: Some(&ext.pkg),
                            receiver_type: None,
                            modules: &modules,
                            args: &args,
                        },
                    )
                }
            };
            let Some(matches) = matches else { continue };
            let call_site = range_of(sf, start(site.node), end(site.node));
            for m in matches {
                let key = format!(
                    "{}|{}|{}|{}|{}|{}",
                    site.from_id,
                    call_site.start_line,
                    call_site.start_col,
                    m.kind,
                    m.target,
                    m.operation
                );
                if out.contains_key(&key) {
                    continue;
                }
                // "ast" when the package came from the receiver's import because its declarations are absent
                let untyped = target.source == "ast";
                let provenance = Provenance {
                    source: if untyped { "ast" } else { "type" }.into(),
                    file: file.to_string(),
                    start_line: call_site.start_line,
                    end_line: call_site.end_line,
                    confidence: if untyped {
                        m.confidence.min(target.confidence)
                    } else {
                        m.confidence
                    },
                    detail: format!("{} ({})", target.to_id, ext.decl_file),
                };
                out.insert(
                    key,
                    EffectFact {
                        symbol_id: site.from_id.clone(),
                        kind: m.kind,
                        target: m.target,
                        operation: m.operation,
                        idempotent: m.idempotent,
                        columns: m.columns,
                        call_site,
                        provenance,
                    },
                );
            }
        }
    }
    let effects = sort_by(out.into_values().collect(), |e| {
        crate::keys![
            &e.symbol_id,
            e.call_site.start_line,
            e.call_site.start_col,
            &e.kind,
            &e.target,
            &e.operation
        ]
    });
    Ok(FileEffects { effects, kindless })
}
