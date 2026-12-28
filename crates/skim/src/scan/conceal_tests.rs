use super::*;
use crate::ops::symbol_search;
use crate::store;
use crate::tmpdir::TmpDir;

const VALUE: &str = "Zq7Kx2mWp9Tn4Rv8Lb3c";

/// A constant's signature holds its value, also in a file that only imports it.
fn session(label: &str) -> (TmpDir, Session) {
    let root = TmpDir::canonical(label);
    let w = |f: &str, t: String| std::fs::write(root.join(f), t).unwrap();
    w("package.json", "{\"name\":\"p\"}\n".into());
    w("keys.ts", format!("export const apiToken = \"{VALUE}\";\n"));
    w(
        "use.ts",
        "import { apiToken } from \"./keys\";\nexport const again = apiToken;\n".into(),
    );
    let mut s = Session::new(root.str(), store::open(root.str()).unwrap()).unwrap();
    s.refresh().unwrap();
    (root, s)
}

/// The answer names use.ts only and holds the value of keys.ts.
fn answer(s: &Session) -> Packet {
    let p = symbol_search(s, "again", 5).unwrap();
    let raw = format!("{p:?}");
    assert!(raw.contains(VALUE) && !raw.contains("keys.ts"), "{raw}");
    p
}

fn is_stale(r: Result<Packet>, why: &str) {
    match r {
        Err(Error::Stale(m)) => {
            assert!(m.contains(&format!("keys.ts {why}")), "{m}");
            assert!(
                m.contains("run the command again") && !m.contains(VALUE),
                "{m}"
            );
        }
        other => panic!("{:?}", other.map(|p| p.sections)),
    }
}

#[test]
fn a_value_of_a_file_the_answer_does_not_name_is_concealed() {
    let (_root, s) = session("conceal-other");
    let p = format!("{:?}", conceal(&s, answer(&s)).unwrap());
    assert!(!p.contains(VALUE) && p.contains("Zq7K...[20 chars]"), "{p}");
}

#[test]
fn a_file_changed_since_the_index_makes_the_answer_stale() {
    let (root, s) = session("conceal-changed");
    let p = answer(&s);
    std::fs::write(root.join("keys.ts"), "export const apiToken = 1;\n").unwrap();
    is_stale(conceal(&s, p), "changed since it was indexed");
}

#[test]
fn a_file_removed_or_unreadable_since_the_index_makes_the_answer_stale() {
    let (root, s) = session("conceal-removed");
    let p = answer(&s);
    std::fs::remove_file(root.join("keys.ts")).unwrap();
    is_stale(conceal(&s, p.clone()), "cannot be read");
    std::fs::create_dir(root.join("keys.ts")).unwrap();
    is_stale(conceal(&s, p), "cannot be read");
}

#[test]
fn an_answer_about_a_changed_file_is_stale() {
    let (root, s) = session("conceal-named");
    let p = symbol_search(&s, "apiToken", 5).unwrap();
    std::fs::write(root.join("keys.ts"), "export const apiToken = 1;\n").unwrap();
    is_stale(conceal(&s, p), "changed since it was indexed");
}

#[test]
fn a_refresh_that_fails_quotes_no_secret() {
    let (root, mut s) = session("conceal-refresh");
    let key = ["AKIA", "QWERTYUIOPASDFGH"].concat();
    std::fs::write(root.join(".skim-rules.yaml"), format!("{key}: 1\n")).unwrap();
    let e = s.refresh().unwrap_err().to_string();
    assert!(e.contains("Unrecognized key") && !e.contains(&key), "{e}");
    let e = s.read_current(|_| Ok(())).unwrap_err().to_string();
    assert!(!e.contains(&key), "{e}");
}

#[test]
fn a_model_gets_a_text_beside_a_changed_file_unless_it_may_hold_its_value() {
    let (root, s) = session("conceal-sent");
    std::fs::write(root.join("keys.ts"), "export const apiToken = 1;\n").unwrap();
    let c = Concealer::new(&s).unwrap();
    let fine = "Rule: jwt-hardcoded-secret\nFinding: use.ts:2 is unused";
    assert_eq!(c.sent(fine).unwrap(), fine);
    for held in [
        format!("again {VALUE}"),
        format!("get https://h/x?k={VALUE}"),
    ] {
        assert!(matches!(c.sent(&held), Err(Error::Stale(_))), "{held}");
    }
}
