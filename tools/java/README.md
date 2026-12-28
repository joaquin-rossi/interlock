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

It contains everything that code outside the package can use, with its Javadoc, in declaration order. Private and package-private code is never shown.

The files are generated, so change the source instead of editing them, and commit both together.

## Commands

### `emit`

```sh
interlock-java emit src/main/java --classpath "$CP"
```

Write the `.ilock` files into the source folder. The classpath is the same one used to compile the code.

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

Javadoc changes are listed without a grade, for a person to review.
