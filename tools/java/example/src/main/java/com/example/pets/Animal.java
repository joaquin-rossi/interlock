package com.example.pets;

/** Any animal. */
public abstract class Animal extends Named<Animal> {
  /** The most years any animal is expected to live. */
  public static final int MAX_AGE = 10 * 20;

  private int age;

  /** For subclasses. */
  protected Animal(String name) {
    super(name);
  }

  /** Returns the sound this animal makes, never null. */
  public abstract String sound();

  /** Called once a year. */
  protected void grow() {
    age++;
  }

  @Override
  Animal self() {
    return this;
  }
}
