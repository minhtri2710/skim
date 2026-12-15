//! Graph export (test/deprules.test.ts, "graph export").

use super::graph::{GraphLevel, build_graph, to_dot, to_mermaid};
use crate::nav::context::NavContext;
use crate::nav::nav_tests::{fixture, indexed};
use crate::slice::graph::CallGraph;

macro_rules! app {
    ($ctx:ident) => {
        let (ws, store) = indexed(&fixture("app"));
        let graph = CallGraph::new(&store);
        let $ctx = NavContext {
            store: &store,
            workspace: &ws,
            graph: &graph,
        };
    };
}

#[test]
fn dot_output_is_deterministic_has_balanced_braces_and_quoted_ids() {
    app!(ctx);
    let dot = to_dot(&build_graph(&ctx, GraphLevel::Module, None, 2).unwrap());
    assert_eq!(
        to_dot(&build_graph(&ctx, GraphLevel::Module, None, 2).unwrap()),
        dot
    );
    assert_eq!(dot.split('{').count(), dot.split('}').count());
    for line in dot
        .split('\n')
        .filter(|l| l.contains("->") || l.contains("[label="))
    {
        assert!(
            crate::re!(r#"^ {2}"[^"]+"( -> "[^"]+")?"#).test(line),
            "{line}"
        );
    }
    assert!(dot.contains("\"src/util/money.ts\" -> \"src/util/format.ts\";"));
}

#[test]
fn mermaid_starts_with_graph_and_a_focus_keeps_nodes_within_depth() {
    app!(ctx);
    let g = build_graph(&ctx, GraphLevel::Module, Some("src/db.ts"), 1).unwrap();
    assert_eq!(
        g.nodes.iter().map(|n| n.id.as_str()).collect::<Vec<_>>(),
        [
            "src/consumers/payment.ts",
            "src/db.ts",
            "src/routes/orders.ts",
            "src/routes/webhooks.ts",
            "src/ui/view.ts"
        ]
    );
    let mermaid = to_mermaid(&g);
    assert!(mermaid.starts_with("graph LR\n"));
    assert!(mermaid.contains("n0 --> n1"));
}

#[test]
fn symbol_and_project_levels() {
    app!(ctx);
    let g = build_graph(&ctx, GraphLevel::Symbol, Some("src/db.ts:saveOrder"), 1).unwrap();
    assert_eq!(
        g.edges
            .iter()
            .map(|e| (e.from.as_str(), e.to.as_str(), e.weight))
            .collect::<Vec<_>>(),
        [("src/routes/orders.ts#callback@9", "src/db.ts#saveOrder", 1)]
    );
    let p = build_graph(&ctx, GraphLevel::Project, None, 2).unwrap();
    assert_eq!(
        p.to_js().to_json(),
        r#"{"level":"project","focus":null,"depth":null,"nodes":[{"id":"","label":"(root)","group":""}],"edges":[]}"#
    );
}
