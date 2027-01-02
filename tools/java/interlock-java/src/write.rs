//! Writes a package's interface as Java.

use std::collections::{BTreeMap, BTreeSet, HashSet};

use crate::{
    interface::{Body, Item},
    project::{ClassName, Directive, Header, ModuleDeclaration, Piece},
};

/// How each imported type is written.
struct Names<'a> {
    package: &'a str,
    /// Every type declared in the file.
    declared: HashSet<&'a ClassName>,
    /// Types from elsewhere that have to be written in full.
    qualified: HashSet<(String, String)>,
}

pub fn module(module: &ModuleDeclaration) -> String {
    let names = Names {
        package: "",
        declared: HashSet::new(),
        qualified: HashSet::new(),
    };
    let mut out = String::new();
    write_header(&names, &module.header, &mut out);
    let open = if module.is_open { "open " } else { "" };
    out.push_str(&format!("{open}module {} {{\n", module.name));
    for directive in &module.directives {
        let to = |modules: &[String]| match modules {
            [] => String::new(),
            _ => format!(" to {}", modules.join(", ")),
        };
        let line = match directive {
            Directive::Requires { module, optional } => {
                let optional = if *optional { "static " } else { "" };
                format!("requires {optional}transitive {module}")
            }
            Directive::Exports {
                package,
                to: modules,
            } => {
                format!("exports {package}{}", to(modules))
            }
            Directive::Opens {
                package,
                to: modules,
            } => format!("opens {package}{}", to(modules)),
            Directive::Provides(service) => format!("provides {service}"),
            Directive::Uses(service) => format!("uses {service}"),
        };
        out.push_str(&format!("  {line};\n"));
    }
    out.push_str("}\n");
    out
}

fn write_header(names: &Names, header: &Header, out: &mut String) {
    if let Some(doc) = &header.doc {
        out.push_str(doc);
        out.push('\n');
    }
    for annotation in &header.annotations {
        if let Piece::Annotation(pieces) = annotation {
            out.push_str(&names.write_all(pieces, &[]));
            out.push('\n');
        }
    }
}

pub fn package(name: &str, header: &Header, items: &[Item]) -> String {
    let mut declared = HashSet::new();
    let mut used = BTreeSet::new();
    let mut taken = HashSet::new();
    for piece in &header.annotations {
        collect(piece, &mut used, &mut taken);
    }
    for item in items {
        visit(item, &mut |item| {
            if let Body::Type { name, .. } = &item.body {
                declared.insert(name);
                taken.insert(name.path[name.path.len() - 1].as_str());
            }
            for piece in item.annotations.iter().chain(&item.signature) {
                collect(piece, &mut used, &mut taken);
            }
        });
    }

    // Two types with the same simple name can't both be imported.
    let mut simple: BTreeMap<&str, (&str, &str)> = BTreeMap::new();
    let mut qualified = HashSet::new();
    let outside = used.iter().filter(|(package, _)| package != name);
    let (lang, rest): (Vec<_>, Vec<_>) = outside.partition(|(package, _)| package == "java.lang");
    for (package, class) in lang.into_iter().chain(rest) {
        if taken.contains(class.as_str()) || simple.contains_key(class.as_str()) {
            qualified.insert((package.clone(), class.clone()));
        } else {
            simple.insert(class, (package, class));
        }
    }
    for (package, class) in used.iter().filter(|(package, _)| package == name) {
        // A nested type can hide a top-level one.
        let top = ClassName {
            package: package.clone(),
            path: vec![class.clone()],
        };
        let hidden = declared
            .iter()
            .any(|other| other.path.len() > 1 && other.path.last() == top.path.last());
        if hidden {
            qualified.insert((package.clone(), class.clone()));
        }
    }
    let mut imports: Vec<String> = simple
        .values()
        .filter(|(package, _)| *package != "java.lang")
        .map(|(package, class)| format!("import {package}.{class};\n"))
        .collect();
    imports.sort();

    let names = Names {
        package: name,
        declared,
        qualified,
    };
    let mut out = String::new();
    write_header(&names, header, &mut out);
    out.push_str(&format!("package {name};\n\n"));
    if !imports.is_empty() {
        out.push_str(&imports.concat());
        out.push('\n');
    }
    write_items(&names, items, &[], &mut out);
    out
}

fn visit<'a>(item: &'a Item, f: &mut impl FnMut(&'a Item)) {
    f(item);
    if let Body::Type { items, .. } = &item.body {
        items.iter().for_each(|item| visit(item, f));
    }
}

fn collect<'a>(
    piece: &'a Piece,
    used: &mut BTreeSet<(String, String)>,
    taken: &mut HashSet<&'a str>,
) {
    match piece {
        Piece::Class(name) => {
            used.insert((name.package.clone(), name.path[0].clone()));
        }
        Piece::Var(name, _) => {
            taken.insert(name);
        }
        Piece::Annotation(pieces) => pieces.iter().for_each(|p| collect(p, used, taken)),
        Piece::Text(_) => {}
    }
}

fn write_items(names: &Names, items: &[Item], within: &[String], out: &mut String) {
    let indent = "  ".repeat(within.len());
    let mut previous: Option<&Item> = None;
    for (i, item) in items.iter().enumerate() {
        if let Some(previous) = previous {
            let compact = matches!(
                (&previous.body, &item.body),
                (Body::Field, Body::Field) | (Body::Constant, Body::Constant)
            ) && item.doc.is_none()
                && previous.doc.is_none();
            if !compact {
                out.push('\n');
            }
        }
        previous = Some(item);
        for line in item.doc.iter().flat_map(|doc| doc.lines()) {
            out.push_str(format!("{indent}{line}").trim_end());
            out.push('\n');
        }
        for annotation in &item.annotations {
            let Piece::Annotation(pieces) = annotation else {
                continue;
            };
            out.push_str(&format!("{indent}{}\n", names.write_all(pieces, within)));
        }
        out.push_str(&indent);
        // A type's header is outside its own body.
        out.push_str(&names.write_all(&item.signature, within));
        match &item.body {
            Body::Constant => {
                let more = matches!(
                    items.get(i + 1),
                    Some(Item {
                        body: Body::Constant,
                        ..
                    })
                );
                let last = i + 1 == items.len();
                out.push_str(if more {
                    ","
                } else if last {
                    ""
                } else {
                    ";"
                });
            }
            Body::Field | Body::Method => out.push(';'),
            Body::Type { items, .. } if items.is_empty() => out.push_str(" {}"),
            Body::Type { name, items } => {
                out.push_str(" {\n");
                write_items(names, items, &name.path, out);
                out.push_str(&indent);
                out.push('}');
            }
        }
        out.push('\n');
    }
}

impl Names<'_> {
    fn write_all(&self, pieces: &[Piece], within: &[String]) -> String {
        pieces
            .iter()
            .map(|piece| self.write(piece, within))
            .collect()
    }

    fn write(&self, piece: &Piece, within: &[String]) -> String {
        match piece {
            Piece::Text(text) => text.clone(),
            Piece::Var(name, _) => name.clone(),
            Piece::Annotation(pieces) => self.write_all(pieces, within) + " ",
            Piece::Class(name) => self.class(name, within),
        }
    }

    fn class(&self, name: &ClassName, within: &[String]) -> String {
        let (last, outer) = name.path.split_last().expect("a name");
        let declares = |path: &[String]| {
            let mut path = path.to_vec();
            path.push(last.clone());
            self.declared.contains(&ClassName {
                package: self.package.to_owned(),
                path,
            })
        };
        // Inside its outer type, a nested type goes by its simple name.
        if name.package == self.package
            && !outer.is_empty()
            && within.starts_with(outer)
            && !(outer.len() + 1..=within.len()).any(|depth| declares(&within[..depth]))
        {
            return last.clone();
        }
        let path = name.path.join(".");
        let top = (name.package.clone(), name.path[0].clone());
        if self.qualified.contains(&top) {
            format!("{}.{path}", name.package)
        } else {
            path
        }
    }
}
