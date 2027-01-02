package com.example.shelter;

import com.example.pets.*;
import java.util.*;
import java.util.function.Predicate;

/**
 * Looks after animals until someone adopts them.
 *
 * @param <A> the kind of animal
 */
@Audited(level = Audited.Level.FULL)
public class Shelter<A extends Animal> {
  public static final String GREETING = "Room for " + Shelter.CAPACITY;
  public static final int CAPACITY = 1 << 6;
  public static final long OPENED = System.currentTimeMillis();

  private final Map<String, A> animals = new HashMap<>();
  private final Ledger ledger = new Ledger();

  /** Takes in an animal. */
  public void admit(A animal) {
    animals.put(animal.name(), animal);
    ledger.add("Admitted " + animal.name());
  }

  /**
   * Hands over an animal.
   *
   * @throws NotFoundException if there is no animal with that name
   */
  public A adopt(String name) throws NotFoundException {
    A animal = animals.remove(name);
    if (animal == null) throw new NotFoundException(name);
    return animal;
  }

  public List<A> search(Predicate<? super A> filter) {
    return animals.values().stream().filter(filter).toList();
  }

  @SafeVarargs
  public static <T extends Animal & Comparable<? super T>> Optional<T> first(T... animals) {
    return Arrays.stream(animals).min(Comparator.naturalOrder());
  }

  /** Returns everything that has happened, oldest first. */
  public Ledger ledger() {
    return ledger;
  }

  int count() {
    return animals.size();
  }

  public static class NotFoundException extends Exception {
    private static final long serialVersionUID = 1;

    private final String name;

    NotFoundException(String name) {
      super(name);
      this.name = name;
    }
  }
}
