//! Java overload selection (JLS 15.12.2) over what the index knows of argument and parameter types: the phases
//! strict, loose and variable arity in order, then the most specific applicable method. Where a type is not known an
//! argument "may" fit, and a maybe that could change the choice leaves the call ambiguous instead of guessing.

/// Whether an argument can be passed to a parameter.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Fit {
    Yes,
    No,
    Maybe,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Phase {
    /// Identity, primitive widening and subtyping.
    Strict,
    /// Also boxing and unboxing.
    Loose,
    /// Also variable arity: each trailing argument against the element type.
    Varargs,
}

/// The parameter an argument is checked against: a declared type, or the array of a varargs parameter passed as one
/// argument (a fixed-arity phase).
#[derive(Clone, Copy, Debug)]
pub enum Slot<'a, T> {
    Of(&'a T),
    Array,
}

/// A same-name method: its parameter types, a varargs parameter by its element type.
pub struct Candidate<'a, T> {
    pub params: &'a [T],
    pub variadic: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Choice {
    One(usize),
    Ambiguous,
    /// No candidate can take these arguments.
    Inapplicable,
}

pub fn primitive(name: &str) -> bool {
    matches!(
        name,
        "byte" | "short" | "char" | "int" | "long" | "float" | "double" | "boolean"
    )
}

/// Identity or widening primitive conversion (JLS 5.1.2), which is also primitive subtyping.
pub fn widens(from: &str, to: &str) -> bool {
    from == to
        || match from {
            "byte" => matches!(to, "short" | "int" | "long" | "float" | "double"),
            "short" | "char" => matches!(to, "int" | "long" | "float" | "double"),
            "int" => matches!(to, "long" | "float" | "double"),
            "long" => matches!(to, "float" | "double"),
            "float" => to == "double",
            _ => false,
        }
}

/// The wrapper class of a primitive.
pub fn boxed(prim: &str) -> Option<&'static str> {
    Some(match prim {
        "boolean" => "Boolean",
        "byte" => "Byte",
        "short" => "Short",
        "char" => "Character",
        "int" => "Integer",
        "long" => "Long",
        "float" => "Float",
        "double" => "Double",
        _ => return None,
    })
}

/// The primitive a wrapper class unboxes to.
pub fn unboxed(class: &str) -> Option<&'static str> {
    [
        "boolean", "byte", "short", "char", "int", "long", "float", "double",
    ]
    .into_iter()
    .find(|p| boxed(p) == Some(class))
}

/// Final java.lang classes whose supertypes are known: String and the wrappers.
pub fn final_lang(class: &str) -> bool {
    class == "String" || unboxed(class).is_some()
}

/// Whether a value of a final java.lang class (final_lang) is one of type ty: Some when that is known.
pub fn lang_is(class: &str, ty: &str) -> Option<bool> {
    if class == ty
        || matches!(ty, "Object" | "Serializable" | "Comparable" | "Constable")
        || (class == "String" && matches!(ty, "CharSequence" | "ConstantDesc"))
        || (ty == "Number" && unboxed(class).is_some_and(|p| p != "boolean" && p != "char"))
        || (ty == "ConstantDesc" && matches!(class, "Integer" | "Long" | "Float" | "Double"))
    {
        return Some(true);
    }
    // another class, primitive or java.lang final type: never a supertype of these
    if final_lang(ty) || primitive(ty) || matches!(ty, "Number" | "CharSequence") {
        return Some(false);
    }
    None
}

fn all(fits: impl Iterator<Item = Fit>) -> Fit {
    let mut out = Fit::Yes;
    for f in fits {
        match f {
            Fit::No => return Fit::No,
            Fit::Maybe => out = Fit::Maybe,
            Fit::Yes => {}
        }
    }
    out
}

/// The parameter argument i is checked against in a phase.
fn slot<'a, T>(c: &Candidate<'a, T>, i: usize, phase: Phase) -> Slot<'a, T> {
    let n = c.params.len();
    if c.variadic && i + 1 >= n {
        if phase == Phase::Varargs {
            Slot::Of(&c.params[n - 1])
        } else {
            Slot::Array
        }
    } else {
        Slot::Of(&c.params[i])
    }
}

/// Picks among same-name candidates for a call with args arguments. fits(i, slot, phase): can argument i go to that
/// parameter; narrower(a, b): is parameter type a a subtype of b (for the most specific method).
pub fn select<T>(
    cands: &[Candidate<T>],
    args: usize,
    fits: impl Fn(usize, Slot<T>, Phase) -> Fit,
    narrower: impl Fn(&T, &T) -> bool,
) -> Choice {
    let status = |c: usize, phase: Phase| -> Fit {
        let cand = &cands[c];
        let n = cand.params.len();
        let shape = match phase {
            Phase::Strict | Phase::Loose => n == args,
            Phase::Varargs => cand.variadic && args + 1 >= n,
        };
        if !shape {
            return Fit::No;
        }
        all((0..args).map(|i| fits(i, slot(cand, i, phase), phase)))
    };
    let phases = [Phase::Strict, Phase::Loose, Phase::Varargs];
    let table: Vec<[Fit; 3]> = (0..cands.len())
        .map(|c| phases.map(|ph| status(c, ph)))
        .collect();
    let possible: Vec<usize> = (0..cands.len())
        .filter(|&c| table[c].iter().any(|f| *f != Fit::No))
        .collect();
    // the code compiles: a call only one candidate can take means that one
    match possible.as_slice() {
        [] => return Choice::Inapplicable,
        [one] => return Choice::One(*one),
        _ => {}
    }
    for (k, phase) in phases.into_iter().enumerate() {
        let open: Vec<usize> = (0..cands.len())
            .filter(|&c| table[c][k] != Fit::No)
            .collect();
        if open.is_empty() {
            continue;
        }
        let more_specific = |c: usize, d: usize| {
            (0..args).all(
                |i| match (slot(&cands[c], i, phase), slot(&cands[d], i, phase)) {
                    (Slot::Of(a), Slot::Of(b)) => narrower(a, b),
                    _ => false,
                },
            )
        };
        // the winner is applicable and more specific than every candidate that is or may be applicable in the phase
        let best: Vec<usize> = open
            .iter()
            .copied()
            .filter(|&c| {
                table[c][k] == Fit::Yes && open.iter().all(|&d| d == c || more_specific(c, d))
            })
            .collect();
        return match best.as_slice() {
            [one] => Choice::One(*one),
            _ => Choice::Ambiguous,
        };
    }
    Choice::Ambiguous
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Primitive and java.lang argument types only; None is an argument of unknown type.
    fn pick(cands: &[(&[&str], bool)], args: &[Option<&str>]) -> Choice {
        let params: Vec<Vec<&str>> = cands.iter().map(|(p, _)| p.to_vec()).collect();
        let cs: Vec<Candidate<&str>> = cands
            .iter()
            .zip(&params)
            .map(|((_, v), p)| Candidate {
                params: p,
                variadic: *v,
            })
            .collect();
        select(
            &cs,
            args.len(),
            |i, slot, phase| match (args[i], slot) {
                (None, _) => Fit::Maybe,
                (Some(_), Slot::Array) => Fit::No,
                (Some(a), Slot::Of(p)) if primitive(p) => {
                    if widens(a, p) {
                        Fit::Yes
                    } else {
                        Fit::No
                    }
                }
                (Some(a), Slot::Of(p)) => {
                    if phase != Phase::Strict
                        && boxed(a).is_some_and(|b| lang_is(b, p) == Some(true))
                    {
                        Fit::Yes
                    } else {
                        Fit::No
                    }
                }
            },
            |a, b| a == b || (primitive(a) && primitive(b) && widens(a, b)),
        )
    }

    #[test]
    fn the_most_specific_applicable_overload_of_the_earliest_phase_wins() {
        let ii: (&[&str], bool) = (&["int", "int"], false);
        let dd: (&[&str], bool) = (&["double", "double"], false);
        let boxed: (&[&str], bool) = (&["Integer", "Integer"], false);
        let var: (&[&str], bool) = (&["int"], true);
        let (i, d) = (Some("int"), Some("double"));
        // int arguments fit both by widening: int,int is more specific
        assert_eq!(pick(&[ii, dd], &[i, i]), Choice::One(0));
        // a double never narrows to int
        assert_eq!(pick(&[ii, dd], &[d, i]), Choice::One(1));
        // boxing is a later phase than widening
        assert_eq!(pick(&[boxed, dd], &[i, i]), Choice::One(1));
        // fixed arity is a phase before variable arity, which takes any count
        assert_eq!(pick(&[ii, var], &[i, i]), Choice::One(0));
        assert_eq!(pick(&[ii, var], &[i, i, i]), Choice::One(1));
        assert_eq!(pick(&[ii, var], &[]), Choice::One(1));
        // an unknown argument either could take leaves the call open; one no candidate takes is inapplicable
        assert_eq!(pick(&[ii, dd], &[None, i]), Choice::Ambiguous);
        assert_eq!(pick(&[ii, dd], &[Some("boolean"), i]), Choice::Inapplicable);
        // an unknown argument only one candidate can take by arity is no doubt
        assert_eq!(
            pick(&[ii, (&["int", "int", "int"], false)], &[None, None]),
            Choice::One(0)
        );
    }
}
