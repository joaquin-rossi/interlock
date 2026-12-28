package com.example.pets;

import java.util.Objects;

/** Not public, so callers only see its methods, listed under the classes that extend it. */
abstract class Named<T> {
  private String name;

  Named(String name) {
    this.name = Objects.requireNonNull(name);
  }

  abstract T self();

  /** Returns the current name, never null. */
  public String name() {
    return name;
  }

  /**
   * Changes the name.
   *
   * @return this, so that calls can be chained
   */
  public T rename(String name) {
    this.name = Objects.requireNonNull(name);
    return self();
  }
}
