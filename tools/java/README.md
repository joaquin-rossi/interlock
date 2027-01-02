# interlock-java

The Java tool for [interlock](../../README.md).

## Files

Each package gets one `.ilock` file, next to its folder. `com.example.pets` is described in `com/example/pets.java.ilock`:

```java
package com.example.pets;

import java.util.List;

/** A dog. */
public class Dog extends Animal {
  public static final int MAX_AGE = 30;

  public Dog();

  /**
   * Returns the names this dog answers to.
   *
   * @return the names, never null
   */
  public List<String> names();
}
```

It contains everything that code outside the package can use, with its Javadoc, in declaration order. Private and package-private code is not shown. One exception is a non-public type that a public member uses, such as a return type. Callers can tell that it exists, so its name and parent types are listed.

Some data outlives the program that wrote it. If a public class is `Serializable` and declares a `serialVersionUID`, that number and the fields that are saved are listed too, even if they are private.

A `module-info.java` also gets a file, `module-info.java.ilock`, with what other modules can see: exported and opened packages, transitive requirements, and services.

The files are generated, so change the source instead of editing them, and commit both together.

The [example project](example/src/main/java/com/example) shows more of what can appear in a file.

## Commands

### `emit`

```sh
interlock-java emit src/main/java --classpath "$CP"
```

Write the `.ilock` files into the source folder. The classpath is the same one used to compile the code.

A JDK is needed. It is taken from `JAVA_HOME`, or else from the `java` on the `PATH`.

### `diff`

```sh
interlock-java diff old/ new/ --old-classpath "$OLD_CP" --new-classpath "$NEW_CP"
```

Compare two folders of `.ilock` files and list what changed for callers. Each change gets two grades, because some changes only affect one kind of caller:

- **Source:** callers who recompile against the new version.
- **Binary:** callers who were compiled against the old version and aren't recompiled.

The grades are:

- `ok`: safe for callers.
- `risk`: can affect some callers.
- `break`: breaks normal use.

Adding, removing or changing an annotation is a `risk`, because its meaning is up to the tools that read it. Java's own annotations, such as `@Deprecated` and `@Target`, are graded by what they do. So are the ones named `@Nullable`, `@NonNull` and similar, from any library: returning null more often is a `risk`, and accepting null more often is `ok` for callers.

A change that makes saved data unreadable, such as a new `serialVersionUID`, is a `break`. A field that is no longer saved is a `risk`.

Javadoc changes are listed without a grade, for a person to review.

With `--json`, the output is a list for other programs to read:

```json
[
  {
    "subject": "com.example.pets.Dog",
    "member": "bark()",
    "description": "removed",
    "source": "break",
    "binary": "break"
  }
]
```

`member` is `null` if the change is about the whole type, package or module. The grades are `null` for Javadoc.

The exit code is 1 if anything is graded `break`.
