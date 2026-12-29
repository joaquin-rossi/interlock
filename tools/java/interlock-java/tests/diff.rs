use std::{collections::BTreeMap, path::PathBuf};

use interlock_java::{Report, diff, java_home, write_files};

/// Compares two versions of package `p`, given as the contents of its `.ilock` file.
fn compare(old: &str, new: &str) -> Report {
    let write = |text: &str| {
        let folder = tempfile::tempdir().unwrap();
        // Generated files have one declaration per line.
        let text = text.replace("; ", ";\n").replace("{ ", "{\n");
        let text = format!("package p;\n\n{text}\n");
        let files = BTreeMap::from([(PathBuf::from("p.java.ilock"), text)]);
        write_files(folder.path(), &files).unwrap();
        folder
    };
    let (old, new) = (write(old), write(new));
    diff(old.path(), new.path(), &[], &[], &java_home().unwrap()).unwrap()
}

/// The changes as `source binary description`.
fn lines(old: &str, new: &str) -> Vec<String> {
    let show = |change: &interlock_java::Change| match change.grades {
        Some((source, binary)) => format!("{source} {binary} {}", change.description),
        None => format!("- - {}", change.description),
    };
    compare(old, new).changes.iter().map(show).collect()
}

/// Members of a class that can be extended.
fn members(old: &str, new: &str) -> Vec<String> {
    let class = |members: &str| format!("public class A {{\n  public A();\n{members}\n}}");
    lines(&class(old), &class(new))
}

#[test]
fn the_same_interface_has_no_changes() {
    let example = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../example/src/main/java");
    let report = diff(&example, &example, &[], &[], &java_home().unwrap()).unwrap();
    assert!(report.changes.is_empty());
    assert_eq!(report.to_string(), "");
}

#[test]
fn order_names_of_variables_and_import_style_do_not_matter() {
    let old = "import java.util.List;
        public class A<T> { public A(); public List<T> a(); public <U> U b(U u); }";
    let new =
        "public class A<E> { public <V> V b(V u); public java.util.List<E> a(); public A(); }";
    assert_eq!(lines(old, new), [""; 0]);
}

#[test]
fn a_method_can_move_to_a_parent() {
    let parent = |a: &str, b: &str| {
        format!(
            "public class Animal {{ public Animal(); {a} }}
             public class Dog extends Animal {{ public Dog(); {b} }}"
        )
    };
    let hide = "public void hide();";
    assert_eq!(
        lines(&parent("", hide), &parent(hide, "")),
        [
            "risk ok hide(): added",
            "ok ok hide(): now inherited from p.Animal"
        ]
    );
    assert_eq!(
        lines(&parent(hide, ""), &parent("", hide)),
        ["break break hide(): removed"]
    );
}

#[test]
fn a_method_can_move_to_a_parent_in_the_jdk() {
    let class = |members: &str| {
        format!("public class A extends java.util.ArrayList<String> {{ public A(); {members} }}")
    };
    assert_eq!(
        lines(&class("public int size();"), &class("")),
        ["ok ok size(): now inherited from java.util.ArrayList"]
    );
}

#[test]
fn return_types() {
    let change = |old, new| members(&format!("public {old} f();"), &format!("public {new} f();"));
    assert_eq!(
        change("Object", "String"),
        ["risk break f(): return type changed from Object to String"]
    );
    assert_eq!(
        change("String", "Object"),
        ["break break f(): return type changed from String to Object"]
    );
    assert_eq!(
        change("java.util.List<String>", "java.util.List<Integer>"),
        ["break ok f(): return type changed from List<String> to List<Integer>"]
    );
}

#[test]
fn overriding_only_matters_where_outsiders_can_override() {
    let class =
        |kind: &str, ty: &str| format!("public {kind}class A {{ public A(); public {ty} f(); }}");
    assert_eq!(
        lines(&class("final ", "Object"), &class("final ", "String")),
        ["ok break f(): return type changed from Object to String"]
    );
}

#[test]
fn parameter_types() {
    let change = |old, new| {
        members(
            &format!("public void f({old} a);"),
            &format!("public void f({new} a);"),
        )
    };
    assert_eq!(
        change("String", "Object"),
        ["risk break f(String): parameters changed to (Object)"]
    );
    assert_eq!(
        change("String", "int"),
        ["break break f(String): removed", "risk ok f(int): added"]
    );
}

#[test]
fn exceptions() {
    let change = |old, new| {
        members(
            &format!("public void f(){old};"),
            &format!("public void f(){new};"),
        )
    };
    let io = " throws java.io.IOException";
    assert_eq!(change("", io), ["break ok f(): now throws IOException"]);
    assert_eq!(
        change(io, ""),
        ["break ok f(): no longer throws IOException"]
    );
    assert_eq!(change("", " throws IllegalStateException"), [""; 0]);
}

#[test]
fn constants() {
    let change = |old, new| {
        members(
            &format!("public static final int X{old};"),
            &format!("public static final int X{new};"),
        )
    };
    assert_eq!(
        change(" = 1", " = 2"),
        ["risk risk X: value changed from 1 to 2"]
    );
    assert_eq!(
        change(" = 1", ""),
        ["break risk X: is no longer a constant"]
    );
}

#[test]
fn enums() {
    assert_eq!(
        lines("public enum E { A }", "public enum E { A, B }"),
        ["risk risk B: added"]
    );
    assert_eq!(
        lines("public enum E { A, B }", "public enum E { A }"),
        ["break break B: removed"]
    );
    assert_eq!(
        lines("public enum E { A, B }", "public enum E { B, A }"),
        ["risk risk enum constants were reordered"]
    );
}

#[test]
fn records() {
    assert_eq!(
        lines("public record R(int a) {}", "public record R(int b) {}"),
        [
            "ok ok R(int): parameters renamed",
            "break break a(): removed",
            "ok ok b(): added"
        ]
    );
    // Documenting the constructor lists it, but it was there before.
    assert_eq!(
        lines(
            "public record R(int a) {}",
            "public record R(int a) {\n/** Doc. */\npublic R(int a);\n}"
        ),
        ["- - R(int): Javadoc changed"]
    );
}

#[test]
fn new_abstract_methods_break_subclasses() {
    let change = |sealed: &str| {
        lines(
            &format!("public {sealed}interface I {{ void a(); }}"),
            &format!("public {sealed}interface I {{ void a(); void b(); }}"),
        )
    };
    assert_eq!(change(""), ["break risk b(): added, abstract"]);
    assert_eq!(change("sealed "), ["ok ok b(): added, abstract"]);
    assert_eq!(
        lines(
            "public interface I {}",
            "public interface I extends Runnable {}"
        ),
        ["break risk became a subtype of Runnable"]
    );
}

#[test]
fn types_that_are_not_public_are_only_compared_by_their_parents() {
    let old = "public class A { public A(); public H h(); } class H extends Thread {}";
    let new = "public class A { public A(); public H h(); } class H {}";
    assert_eq!(
        lines(old, new),
        ["break break no longer a subtype of Thread"]
    );
}

#[test]
fn documentation_has_no_grade_and_is_not_breaking() {
    let report = compare(
        "/** One. */\npublic interface A {}",
        "/** Two. */\npublic interface A {}",
    );
    assert!(!report.is_breaking());
    assert_eq!(
        report.to_string(),
        "source  binary\n\np.A\n-       -       Javadoc changed\n"
    );
}

#[test]
fn wildcards() {
    let returns = |old, new| {
        members(
            &format!("public java.util.List<{old}> f();"),
            &format!("public java.util.List<{new}> f();"),
        )[0]
        .split(' ')
        .next()
        .unwrap()
        .to_owned()
    };
    assert_eq!(returns("String", "? extends String"), "break");
    assert_eq!(returns("? extends CharSequence", "String"), "risk");
    assert_eq!(returns("? super String", "CharSequence"), "risk");
    assert_eq!(returns("? super CharSequence", "String"), "break");
    assert_eq!(returns("?", "Integer"), "risk");
}

#[test]
fn type_variables_are_worked_out_from_the_arguments() {
    let change = |old, new| {
        members(
            &format!("public void f({old} a);"),
            &format!("public {new} a);"),
        )
    };
    let list = "java.util.List<Integer>";
    assert_eq!(
        change(list, "<T extends Number> void f(java.util.List<T>"),
        ["risk ok f(List<Integer>): parameters changed to (List<T>)"]
    );
    assert_eq!(
        change(list, "<T extends CharSequence> void f(java.util.List<T>"),
        ["break ok f(List<Integer>): parameters changed to (List<T>)"]
    );
}

#[test]
fn moving_to_a_generic_parent_changes_what_compiled_callers_need() {
    let classes = |parent: &str, class: &str| {
        format!(
            "public class P<T> {{ public P(); {parent} }}
             public class A extends P<String> {{ public A(); {class} }}"
        )
    };
    let parent = "public T get();";
    assert_eq!(
        lines(
            &classes(parent, "public String get();"),
            &classes(parent, "")
        ),
        [
            "ok ok get(): now inherited from p.P",
            "ok break get(): compiled return type changed to Object"
        ]
    );
    assert_eq!(
        lines(
            &classes(parent, ""),
            &classes(parent, "public String get();")
        ),
        [""; 0]
    );
}

#[test]
fn arguments_of_parents() {
    let class = |parent: &str| format!("public class A extends {parent} {{ public A(); }}");
    let list = "java.util.ArrayList";
    let change = |old: &str, new: &str| {
        lines(
            &class(&format!("{list}{old}")),
            &class(&format!("{list}{new}")),
        )
    };
    assert_eq!(
        change("<String>", "<Integer>"),
        ["break ok parent changed from ArrayList<String> to ArrayList<Integer>"]
    );
    assert_eq!(
        change("<String>", ""),
        ["break ok parent changed from ArrayList<String> to ArrayList"]
    );
}

#[test]
fn a_tighter_bound_changes_compiled_members() {
    let class = |bound: &str| format!("public class A<T{bound}> {{ public A(); public T f(); }}");
    assert_eq!(
        lines(&class(""), &class(" extends Number")),
        [
            "risk ok type parameter bounds changed",
            "ok break f(): compiled return type changed to Number"
        ]
    );
}

#[test]
fn a_class_that_cannot_be_extended_any_more() {
    assert_eq!(
        lines(
            "public abstract class A { protected A(); protected void f(); public void g(); }",
            "public abstract class A { public void g(); }"
        ),
        ["break break can no longer be extended"]
    );
}

#[test]
fn lambdas() {
    assert_eq!(
        lines(
            "public interface I { void a(); }",
            "public interface I { default void a(); }"
        ),
        ["break ok can no longer be written as a lambda"]
    );
    // Every class already has this method.
    let equals = "public interface I { void a(); boolean equals(Object o); }";
    assert_eq!(lines("public interface I { void a(); }", equals), [""; 0]);
}

#[test]
fn new_default_methods_can_conflict_with_other_interfaces() {
    assert_eq!(
        lines(
            "public interface I {}",
            "public interface I { default void a(); }"
        ),
        ["risk risk a(): added"]
    );
}

#[test]
fn overloads() {
    let class = |members: &str| format!("public final class A {{ {members} }}");
    let change = |old: &str, new: &str| {
        let old = format!("public void f({old} a);");
        let new = format!("{old} public void f({new});");
        lines(&class(&old), &class(&new))
    };
    assert_eq!(change("String", "Integer a"), ["risk ok f(Integer): added"]);
    assert_eq!(change("String", "int a"), ["ok ok f(int): added"]);
    assert_eq!(
        change("String...", "String a, String b"),
        ["risk ok f(String, String): added"]
    );
}

#[test]
fn annotation_types() {
    let change = |old: &str, new: &str| {
        let ty = |annotation: &str| {
            format!("import java.lang.annotation.*;\n{annotation}\npublic @interface N {{}}")
        };
        lines(&ty(old), &ty(new))
    };
    let both = "@Target({ElementType.METHOD, ElementType.TYPE})";
    let one = "@Target(ElementType.TYPE)";
    assert_eq!(change(both, one), ["break ok can be used in fewer places"]);
    assert_eq!(change(one, both), ["ok ok can be used in more places"]);
    assert_eq!(change("", one), ["break ok can be used in fewer places"]);
    assert_eq!(
        change("@Retention(RetentionPolicy.RUNTIME)", ""),
        ["risk risk is no longer available at run time"]
    );
    assert_eq!(
        change("", "@Retention(RetentionPolicy.SOURCE)"),
        ["risk ok is no longer kept in class files"]
    );
    assert_eq!(
        change("@Inherited", ""),
        ["risk risk is no longer inherited"]
    );
}

#[test]
fn deprecation() {
    assert_eq!(
        members("public void f();", "@Deprecated\npublic void f();"),
        ["ok ok f(): now deprecated"]
    );
}

#[test]
fn annotations_inside_types() {
    let file = |f: &str, extra: &str| {
        format!(
            "import java.lang.annotation.*;\n@Target(ElementType.TYPE_USE)\npublic @interface N {{}}
             public final class A {{ {f} {extra} }}"
        )
    };
    let change = |old: &str, new: &str| lines(&file(old, ""), &file(new, ""));
    let plain = "public java.util.Map<String, String> f(String[] a);";
    for (annotated, place) in [
        (
            "public java.util.Map<@N String, String> f(String[] a);",
            "type",
        ),
        (
            "public java.util.Map<String, @N String> f(String[] a);",
            "type",
        ),
        (
            "public java.util.Map<String, String> f(String @N [] a);",
            "parameters",
        ),
        (
            "public java.util.Map<String, String> f(@N String[] a);",
            "parameters",
        ),
    ] {
        assert_eq!(
            change(plain, annotated),
            [format!("risk risk f(String[]): added @N in the {place}")]
        );
        assert_eq!(
            change(annotated, plain),
            [format!("risk risk f(String[]): removed @N in the {place}")]
        );
        assert_eq!(change(annotated, annotated), [""; 0]);
    }
    assert_eq!(
        change(
            "public java.util.Map<@N String, String> f();",
            "public java.util.Map<String, @N String> f();"
        ),
        ["risk risk f(): moved @N in the type"]
    );
}

#[test]
fn annotations() {
    let change = |old: &str, new: &str| {
        let file = |annotations: &str| {
            format!(
                "public @interface N {{ String value() default \"\"; }}
                 public @interface Deprecated {{}}
                 public final class A {{ {annotations} public void f(); }}"
            )
        };
        lines(&file(old), &file(new))
    };
    assert_eq!(change("", "@N"), ["risk risk f(): added @N"]);
    assert_eq!(change("@N", ""), ["risk risk f(): removed @N"]);
    assert_eq!(
        change("@N(\"a\")", "@N(\"b\")"),
        ["risk risk f(): changed @N(\"a\") to @N(\"b\")"]
    );
    // Only Java's own annotation has a rule.
    assert_eq!(
        change("", "@Deprecated"),
        ["risk risk f(): added @Deprecated"]
    );
    assert_eq!(
        change("@Deprecated", "@java.lang.Deprecated"),
        [
            "ok ok f(): now deprecated",
            "risk risk f(): removed @Deprecated"
        ]
    );
    assert_eq!(
        change("", "@SafeVarargs"),
        ["ok ok f(): added @SafeVarargs"]
    );
    assert_eq!(
        lines(
            "@FunctionalInterface public interface I { void f(); }",
            "public interface I { void f(); }"
        ),
        ["ok ok removed @FunctionalInterface"]
    );
}
