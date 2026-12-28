use std::{fs, path::Path};

use interlock_java::{Output, emit, java_home, write_files};

/// Runs `emit` on files given as `(path, contents)`.
fn run(files: &[(&str, &str)]) -> anyhow::Result<Output> {
    let folder = tempfile::tempdir()?;
    for (path, text) in files {
        let path = folder.path().join(path);
        fs::create_dir_all(path.parent().unwrap())?;
        fs::write(path, text)?;
    }
    emit(folder.path(), &[], &java_home()?)
}

/// The generated file for package `p`, where every file is in that package.
fn package(files: &[&str]) -> String {
    let named: Vec<(String, String)> = files
        .iter()
        .enumerate()
        .map(|(i, text)| (format!("p/F{i}.java"), format!("package p;\n{text}")))
        .collect();
    let named: Vec<(&str, &str)> = named
        .iter()
        .map(|(a, b)| (a.as_str(), b.as_str()))
        .collect();
    let mut output = run(&named).unwrap();
    output
        .files
        .remove(Path::new("p.java.ilock"))
        .expect("a file for p")
}

#[test]
fn example_is_up_to_date() {
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("../example/src/main/java");
    let output = emit(&source, &[], &java_home().unwrap()).unwrap();
    assert_eq!(output.warnings, [""; 0]);
    assert_eq!(output.files.len(), 2);
    for (path, text) in output.files {
        assert_eq!(fs::read_to_string(source.join(path)).unwrap(), text);
    }
}

#[test]
fn moving_a_method_to_a_package_private_parent_changes_nothing() {
    let before = package(&["public class Dog { public void bark() {} public void hide() {} }"]);
    let after = package(&[
        "public class Dog extends Base { public void bark() {} }",
        "class Base { public void hide() {} }",
    ]);
    assert_eq!(before, after);
}

#[test]
fn package_private_parents_are_replaced_by_their_own_parents() {
    let text = package(&[
        "public class A extends B<String> implements D { public void own(String s) {} }",
        "abstract class B<T> extends java.util.ArrayList<T[]> implements Comparable<T> {
           public void own(T t) {}
           public java.util.Map<T, T[]> map(T t) { return null; }
           public int compareTo(T t) { return 0; }
           protected static final int X = 1;
           void internal() {}
         }",
        "interface D { int Y = 2; default void d() {} static void s() {} }",
    ]);
    assert_eq!(
        text,
        "package p;

import java.util.ArrayList;
import java.util.Map;

public class A extends ArrayList<String[]> implements Comparable<String> {
  public A();

  public void own(String s);

  public Map<String, String[]> map(String t);

  public int compareTo(String t);

  protected static final int X = 1;
  public static final int Y = 2;

  public void d();
}
"
    );
}

#[test]
fn protected_members_need_a_class_that_can_be_extended() {
    let member = "protected void m() {}";
    let open = package(&[&format!("public class A {{ {member} }}")]);
    assert!(open.contains("protected void m();"));
    for class in [
        format!("public final class A {{ {member} }}"),
        format!("public class A {{ A() {{}} {member} }}"),
        format!("public sealed class A permits B {{ {member} }} final class B extends A {{}}"),
    ] {
        assert!(!package(&[&class]).contains("void m"), "{class}");
    }
    // Outsiders can extend A through B.
    let through = format!("public sealed class A permits B {{ {member} }}");
    let text = package(&[&through, "public non-sealed class B extends A {}"]);
    assert!(text.contains("void m"));
}

#[test]
fn types_with_the_same_name_are_written_in_full() {
    let text = package(&[
        "public class A { public java.util.List<String> a() { return null; } }",
        "public class B { public java.awt.List b() { return null; } }",
        "public class C { public Object c() { return null; } public static class Object {} }",
        "public class D { public Object d() { return null; } }",
    ]);
    assert!(text.contains("import java.awt.List;\n"));
    assert!(text.contains("public java.util.List<String> a();"));
    assert!(text.contains("public List b();"));
    assert!(text.contains("public Object c();"));
    assert!(text.contains("public java.lang.Object d();"));
}

#[test]
fn constants_are_evaluated() {
    let text = package(&["import static java.lang.Integer.MAX_VALUE;
         public class A {
           public static final long BIG = MAX_VALUE + 1L, NEXT = BIG * 2;
           public static final byte B = (byte) 0xFF;
           public static final String S = \"a\" + 'b' + 1 + 2.0 + true + null;
           public static final String T = \"a\" + 'b' + 1 + 2.0 + true;
           public static final double D = 1 / 2 + 1e10;
           public static final boolean Z = B < 0 && T == \"x\";
           public static final Integer BOXED = 1;
           public final int[] array = {1}, more[] = {};
           public static int notFinal = 1;
         }"]);
    for line in [
        "long BIG = 2147483648L;",
        "long NEXT = 4294967296L;",
        "byte B = -1;",
        "String S;",
        "String T = \"ab12.0true\";",
        "double D = 1.0E10;",
        "boolean Z = false;",
        "Integer BOXED;",
        "final int[] array;",
        "final int[][] more;",
        "static int notFinal;",
    ] {
        assert!(text.contains(line), "{line} not in:\n{text}");
    }
}

#[test]
fn redundant_modifiers_are_left_out() {
    let short = package(&["public interface A { int X = 1; void a(); enum E { P } class C {} }"]);
    let long = package(&["public abstract interface A {
           public static final int X = 1;
           public abstract void a();
           public static enum E { P; }
           public static class C { public C() {} }
         }"]);
    assert_eq!(short, long);
}

#[test]
fn a_non_public_type_that_a_public_member_uses_is_listed_without_its_members() {
    let text = package(&[
        "public class A {
           public Hidden<String> h() { return null; }
           public Other.Inner i() { return null; }
           private static class P extends Exception { public int x; }
           protected java.util.List<P> p() { return null; }
         }",
        "/** Internal. */
         final class Hidden<T> extends Base implements Comparable<T> {
           public Hidden() {}
           public int compareTo(T t) { return 0; }
         }
         class Base extends Thread { public Unused u; }
         class Unused {}
         class Other { record Inner(int a) {} class Unused {} }",
    ]);
    assert_eq!(
        text,
        "package p;

import java.util.List;

public class A {
  public A();

  public Hidden<String> h();

  public Other.Inner i();

  class P extends Exception {}

  protected List<P> p();
}

class Hidden<T> extends Thread implements Comparable<T> {}

class Other {
  class Inner extends Record {}
}
"
    );
}

#[test]
fn a_type_that_cannot_be_found_is_an_error() {
    let error = run(&[("p/A.java", "package p;\npublic class A { public Nope n; }")]).unwrap_err();
    assert!(format!("{error:#}").contains("A.java:2: cannot find type Nope"));
}

#[test]
fn syntax_errors_only_matter_outside_method_bodies() {
    assert!(run(&[("p/A.java", "package p; public class A { public void }")]).is_err());
    let text = package(&["public class A { public A() { int x = 1; this(x); } A(int x) {} }"]);
    assert!(text.contains("public A();"));
}

#[test]
fn files_for_packages_that_are_gone_are_removed() {
    let folder = tempfile::tempdir().unwrap();
    let source = folder.path();
    fs::create_dir(source.join("p")).unwrap();
    fs::write(source.join("p/A.java"), "package p; public class A {}").unwrap();
    fs::write(source.join("old.java.ilock"), "package old;").unwrap();
    let output = emit(source, &[], &java_home().unwrap()).unwrap();
    write_files(source, &output.files).unwrap();
    assert!(source.join("p.java.ilock").exists());
    assert!(!source.join("old.java.ilock").exists());
}

#[test]
fn nested_types_of_package_private_parents_are_listed_under_the_types_that_inherit_them() {
    let text = package(&[
        "public class A extends B<String> { public Node<Integer> first() { return null; } }",
        "class B<T> {
           public static class Node<E> { public Node<E> next() { return null; } }
           public Node<T> node() { return null; }
           static class Internal {}
         }",
        "public class C extends B<Long> {}",
        "public class D implements E {} interface E { class Inner { Inner() {} } }",
    ]);
    assert_eq!(
        text,
        "package p;

public class A {
  public A();

  public Node<Integer> first();

  public static class Node<E> {
    public Node();

    public Node<E> next();
  }

  public Node<String> node();
}

public class C {
  public C();

  public static class Node<E> {
    public Node();

    public A.Node<E> next();
  }

  public A.Node<Long> node();
}

public class D {
  public D();

  public static class Inner {}
}
"
    );
}

#[test]
fn a_method_that_outsiders_cannot_implement_prevents_extending() {
    let class = |members: &str| {
        package(&[&format!(
            "public abstract class A {{ protected void p() {{}} {members} }}"
        )])
    };
    assert!(class("void hidden() {}").contains("public A();"));
    let closed = class("abstract void hidden();");
    assert_eq!(closed, "package p;\n\npublic abstract class A {}\n");

    // A subclass in the package can implement it, and then be extended.
    let text = package(&[
        "public abstract class A { abstract void hidden(); }",
        "public abstract class B extends A { void hidden() {} }",
    ]);
    assert!(!text.contains("A();"));
    assert!(text.contains("public B();"));
}

#[test]
fn type_variables_with_the_same_name_are_kept_apart() {
    let text = package(&[
        "public class A<U> extends B<U> {}",
        "class B<T> { public <U> U pick(T a, U b) { return b; } }",
    ]);
    assert!(text.contains("public <U2> U2 pick(U a, U2 b);"), "{text}");
}

#[test]
fn modules_can_be_imported() {
    // `java.se` has no packages of its own, only modules that it passes on.
    let text = package(&[
        "import module java.base;\nimport module java.se;\nimport java.util.List;
         /** Doc. */
         public class A { public List<Connection> a(Path p) { return null; } }",
    ]);
    assert!(text.contains("import java.nio.file.Path;"), "{text}");
    assert!(text.contains("import java.sql.Connection;"), "{text}");
    assert!(text.contains("/** Doc. */"), "{text}");

    let output = run(&[
        (
            "module-info.java",
            "module m { exports p; exports q to other; }",
        ),
        ("p/A.java", "package p; public class A {}"),
        (
            "r/B.java",
            "package r; import module m; public class B extends A {}",
        ),
    ])
    .unwrap();
    assert!(output.files[Path::new("r.java.ilock")].contains("import p.A;"));

    let error = run(&[(
        "p/A.java",
        "package p; import module nope; public class A {}",
    )]);
    let error = error.unwrap_err().to_string();
    assert!(error.contains("cannot find module nope"), "{error}");
}

#[test]
fn nested_types_can_extend_the_hidden_type_that_contains_them() {
    let text = package(&[
        "class A { public static class N extends A { public void n() {} } public void a() {} }",
        "public class B extends A {}",
        "class C { public static class M extends D {} }",
        "class D { public static class O extends C {} }",
        "public class E extends C {}",
        "public class F extends D {}",
    ]);
    assert_eq!(text.matches("class N ").count(), 1, "{text}");
    assert_eq!(text.matches("class M ").count(), 1, "{text}");
    assert_eq!(text.matches("class O ").count(), 1, "{text}");
}
