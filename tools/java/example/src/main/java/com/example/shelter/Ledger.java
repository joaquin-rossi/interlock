package com.example.shelter;

import java.util.ArrayList;
import java.util.Iterator;
import java.util.List;

/** Not public, but a public method returns it, so its name and parent types are listed. */
class Ledger implements Iterable<String> {
  private final List<String> entries = new ArrayList<>();

  void add(String entry) {
    entries.add(entry);
  }

  @Override
  public Iterator<String> iterator() {
    return entries.iterator();
  }
}
