# interlock

interlock is a set of tools for generating readable files that describe the public interface of a codebase. The files are checked in, so reviewers see interface changes in code review, and two versions can be compared to find out which changes break callers.

Types and signatures are only part of the contract with callers. The rest is behaviour, which is described in doc comments, so those are copied into the `.ilock` file too. Breaking changes to types and signatures can be detected automatically. Changes to documented behaviour can't be judged that way, but reviewers see them next to the signatures they describe.

The idea was taken from Josh Haberman's [An Ode to Header Files](https://blog.reverberate.org/2025/01/27/an-ode-to-header-files.html).

## Principles

- **Only the interface.** Signatures and doc comments are included, and implementation details are left out.
- **One file per unit that hides things from outsiders**, such as a Java or Go package, a Rust crate, or a Python module.
- **Familiar syntax.** Each file is written in the language it describes, including its imports.
- **Meaning, not text.** Versions are compared by what they mean to callers, not line by line.
- **Small tools.** Each command does one job and can be combined with others.

## Tools

A separate tool is planned for each language, all with the same two commands:

- `emit`: turn source code into `.ilock` files.
- `diff`: compare two sets of `.ilock` files to see what could break callers.

| Language                     | Tool             |
| ---------------------------- | ---------------- |
| [Java](tools/java/README.md) | `interlock-java` |
