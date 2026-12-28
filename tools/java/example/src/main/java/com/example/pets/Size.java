package com.example.pets;

public enum Size {
  /** Up to 10 kg. */
  SMALL(10),
  /** Everything else. */
  LARGE(100);

  private final int maxWeight;

  Size(int maxWeight) {
    this.maxWeight = maxWeight;
  }

  /** Returns the weight in kg that this size goes up to. */
  public int maxWeight() {
    return maxWeight;
  }
}
