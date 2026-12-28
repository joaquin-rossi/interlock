package com.example.pets;

/** A dog. */
public final class Dog extends Animal {
  private final Size size;

  public Dog(String name, Size size) {
    super(name);
    this.size = size;
  }

  public Size size() {
    return size;
  }

  @Override
  public String sound() {
    return size == Size.SMALL ? "yip" : "woof";
  }

  /** @deprecated Use {@link #sound()} instead. */
  @Deprecated(since = "2")
  public String bark() {
    return sound();
  }
}
