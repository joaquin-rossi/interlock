package com.example.shelter;

import static java.lang.annotation.ElementType.TYPE;

import java.lang.annotation.Retention;
import java.lang.annotation.RetentionPolicy;
import java.lang.annotation.Target;

/** Marks code that is audited. */
@Retention(RetentionPolicy.RUNTIME)
@Target(TYPE)
public @interface Audited {
  Level level() default Level.BASIC;

  String[] reviewers() default {};

  enum Level {
    BASIC,
    FULL
  }
}
