package com.example.pets;

/** What an animal eats. */
public sealed interface Food {
  /** Returns the energy in kcal. */
  int energy();

  default boolean isTreat() {
    return energy() < 50;
  }

  record Kibble(int grams) implements Food {
    /** Creates a portion. Throws if {@code grams} is negative. */
    public Kibble {
      if (grams < 0) throw new IllegalArgumentException("negative portion");
    }

    @Override
    public int energy() {
      return grams * 4;
    }
  }

  record Bone(Size size) implements Food {
    @Override
    public int energy() {
      return size.maxWeight();
    }
  }
}
