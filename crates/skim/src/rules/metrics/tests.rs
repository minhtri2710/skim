use super::*;
use skim_core::model::Range;

/// A function symbol starting where needle first occurs in text (1-based line and UTF-16 column, ASCII here).
fn sym(text: &str, id: &str, kind: &str, needle: &str) -> SymbolFact {
    let at = text
        .find(needle)
        .unwrap_or_else(|| panic!("{needle} not in text"));
    let line = text[..at].matches('\n').count() as i64 + 1;
    let col = (at - text[..at].rfind('\n').map_or(0, |i| i + 1)) as i64 + 1;
    SymbolFact {
        id: id.into(),
        kind: kind.into(),
        name: id.rsplit('#').next().unwrap().into(),
        file: "f".into(),
        range: Range {
            start_line: line,
            start_col: col,
            end_line: line,
            end_col: col,
        },
        exported: false,
        signature: String::new(),
        body_hash: String::new(),
        decorators: vec![],
        concealed: String::new(),
    }
}

fn m(cyclomatic: u32, cognitive: u32, nesting: u32) -> Metrics {
    Metrics {
        cyclomatic,
        cognitive,
        nesting,
    }
}

const GO: &str = r#"package p

func A(x int, ok bool) int {
	if x > 0 && ok {
		for i := 0; i < x; i++ {
			switch i {
			case 1:
			case 2, 3:
			default:
			}
		}
	} else if x < 0 || !ok || ok {
		return -1
	} else {
	}
	// if a && b || c { }
	s := "if && || for"
	_ = s
	f := func() bool { return x > 1 && ok }
	_ = f
	return 0
}

func B(ch chan int, v any) {
	select {
	case <-ch:
	default:
	}
	switch v.(type) {
	case int:
	case string:
	default:
	}
outer:
	for {
		break outer
	}
	goto outer
}

func C(a, b, c bool) bool { return a && b || c }

func D(a, b, c bool) bool { return a && (b && c) }

func (s *S) E() {
	if true {
		if true {
			if true {
				if true {
					if true {
					}
				}
			}
		}
	}
}
"#;

#[test]
fn go_counts_decisions_structures_nesting_and_runs_of_boolean_operators_by_hand() {
    let syms = [
        sym(GO, "a#A", "function", "func A"),
        sym(GO, "a#B", "function", "func B"),
        sym(GO, "a#C", "function", "func C"),
        sym(GO, "a#D", "function", "func D"),
        sym(GO, "a#S.E", "method", "func (s *S) E"),
    ];
    let refs: Vec<&SymbolFact> = syms.iter().collect();
    let out = measure("go", "a.go", GO, &refs).unwrap().metrics;
    // A: 1 + if, &&, for, two non-default cases, else if, two ||, the closure's && (not a symbol: counted here);
    // comments and strings count nothing. Cognitive: if 1, && 1, for 1+1, switch 1+2, else if 1, || run 1, else 1,
    // the closure's && 1.
    assert_eq!(out["a#A"], m(10, 11, 3));
    // B: a non-default comm case, two non-default type cases, for; select, type switch, for, labeled break, goto
    assert_eq!(out["a#B"], m(5, 5, 1));
    // a && b || c is two runs, a && (b && c) one
    assert_eq!(out["a#C"], m(3, 2, 0));
    assert_eq!(out["a#D"], m(3, 1, 0));
    // five nested ifs: 1+2+3+4+5
    assert_eq!(out["a#S.E"], m(6, 15, 5));
    assert_eq!(out.len(), 5);
}

const TS: &str = r#"export function a(x: number, ok: boolean): number {
  if (x > 0 && ok) {
    for (const i of [1, 2]) {
      try {
        g(i ?? 0);
      } catch (e) {
      }
    }
  } else if (x < 0 || !ok) {
    return -1;
  } else {
    x ||= 1;
  }
  const y = ok ? 1 : 2;
  switch (x) {
    case 1:
      break;
    default:
      break;
  }
  // if (a && b) { while (c) {} }
  const s = "if && || ?? while";
  [1].map((v) => v > 1 && ok);
  function inner(z: number) {
    if (z) {
      return 1;
    }
    return 0;
  }
  return y + inner(1) + s.length + h(o?.p);
}

export const c = (p: boolean, q: boolean, r: boolean) => p && q || r;

class K {
  m(n: number) {
    do {
      n--;
    } while (n > 0);
  }
}
"#;

#[test]
fn typescript_counts_its_own_body_and_measures_a_nested_symbol_apart() {
    let syms = [
        sym(TS, "t#a", "function", "export function a"),
        sym(TS, "t#a.inner", "function", "function inner"),
        sym(TS, "t#c", "arrow", "c = "),
        sym(TS, "t#K.m", "method", "m(n"),
    ];
    let refs: Vec<&SymbolFact> = syms.iter().collect();
    let out = measure("typescript", "t.ts", TS, &refs).unwrap().metrics;
    // a: 1 + if, &&, for-of, ??, catch, else if, ||, ||=, ?:, case 1, the arrow's && (not a symbol); default, else,
    // optional chaining, comments and strings count nothing, inner's if is inner's. Cognitive: if 1, && 1,
    // for 1+1, catch 1+2, else if 1, || 1, else 1, ?: 1, switch 1, the arrow's && 1.
    assert_eq!(out["t#a"], m(12, 13, 3));
    assert_eq!(out["t#a.inner"], m(2, 1, 1));
    assert_eq!(out["t#c"], m(3, 2, 0));
    assert_eq!(out["t#K.m"], m(2, 1, 1));
    assert_eq!(out.len(), 4);
}

#[test]
fn a_language_without_a_measurer_has_no_number() {
    let text = "sub f {\n  if ($x) { return 1; }\n}\n";
    let s = sym(text, "p#f", "function", "sub f");
    assert_eq!(measure("perl", "p.pl", text, &[&s]), None);
}

/// Measures text with symbols at the needles (id, kind, needle) and returns the metrics with what had no number.
fn run(lang: &str, path: &str, text: &str, at: &[(&str, &str, &str)]) -> Measurement {
    let syms: Vec<SymbolFact> = at.iter().map(|(id, k, n)| sym(text, id, k, n)).collect();
    let refs: Vec<&SymbolFact> = syms.iter().collect();
    measure(lang, path, text, &refs).unwrap()
}

#[test]
fn a_syntax_error_or_a_start_with_no_function_gives_no_number() {
    let text = "def f(x):\n    if x:\n        return 1 +\n    return 0\n\ndef g():\n    return 2\n";
    let out = run(
        "python",
        "p.py",
        text,
        &[
            ("p#f", "function", "def f"),
            ("p#g", "function", "def g"),
            ("p#h", "function", "return 2"),
        ],
    );
    assert!(!out.metrics.contains_key("p#f"), "{out:?}");
    assert_eq!(out.unparsed, ["p#f"]);
    assert_eq!(out.unmatched, ["p#h"]);
    assert_eq!(out.metrics["p#g"], m(1, 0, 0));
}

#[test]
fn an_error_held_in_one_argument_list_keeps_the_number_of_the_structure_around_it() {
    // Go 1.26 new(expr): the grammar gives an ERROR inside new(...)'s parentheses; the if around it still counts
    let text = "package p

func f(t T, ok bool) *int {
	if ok {
		return new(len(t.x))
	}
	return new(t.Layout.Name)
}

func g(ok bool) int {
	if ok {
		return 1 +
	}
	return 0
}
";
    let out = run(
        "go",
        "p.go",
        text,
        &[("p#f", "function", "func f"), ("p#g", "function", "func g")],
    );
    assert_eq!(out.metrics["p#f"], m(2, 1, 1));
    assert_eq!(out.unparsed, ["p#g"]);
}
