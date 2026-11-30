// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client;

import io.mnemic.client.internal.protocol.MqlText;
import java.util.ArrayList;
import java.util.Collections;
import java.util.HashSet;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;
import java.util.Objects;
import java.util.Set;
import org.jspecify.annotations.Nullable;

/**
 * One MQL statement and its named parameters. A value reaches the server only as a parameter, never as text.
 *
 * <p>{@link #of(String, Map)} takes text written by hand with {@code @name} parameters and sends it as written. The
 * {@linkplain #builder() builder} composes text, names and values safely, reading its text by MQL's lexical rules:
 * {@link Builder#name(String...)} writes each name in brackets with each {@code ]} doubled, and
 * {@link Builder#value(Object)} binds each value as a parameter {@code @p1}, {@code @p2} and on, skipping every
 * parameter the text already uses, refusing a value where no parameter can stand, inside a string literal, a bracketed
 * name or a comment, or touching a name. A value may stand inside an array literal, as an element. Text that would
 * continue the name or the value just before it is refused.
 *
 * <p>A parameter binds by its Java class, never by its value: {@code Boolean} as {@code BOOL}, {@code Byte},
 * {@code Short}, {@code Integer} and {@code Long} as {@code INT8} to {@code INT64}, {@code Float} and {@code Double}
 * as {@code FLOAT64} (a float as the {@code FLOAT64} of the same value), {@code BigDecimal} as {@code DECIMAL} with its
 * scale and {@code BigInteger} as a {@code DECIMAL} of scale 0, {@code String} as {@code STRING}, {@code byte[]} as
 * {@code BYTES}, {@code float[]} as {@code VECTOR}, {@code UUID} as {@code GUID}, {@code OffsetDateTime} and
 * {@code Instant} as {@code DATETIME}, {@code LocalDate} as {@code DATEONLY}, {@code LocalTime} as {@code TIMEONLY}
 * and {@code null} as the NULL tag. Any other value is refused when the request is sent.
 */
public final class Statement {
    private final String text;
    private final Map<String, @Nullable Object> parameters;

    private Statement(String text, Map<String, @Nullable Object> parameters) {
        this.text = text;
        this.parameters = parameters;
    }

    /** A statement without parameters, sent as written. */
    public static Statement of(String mql) {
        return new Statement(Objects.requireNonNull(mql, "mql"), Map.of());
    }

    /** A statement whose {@code @name} parameters the map binds, sent as written. */
    public static Statement of(String mql, Map<String, ?> parameters) {
        Objects.requireNonNull(mql, "mql");
        Map<String, @Nullable Object> copy = new LinkedHashMap<>();
        for (Map.Entry<String, ?> entry : parameters.entrySet()) {
            copy.put(Objects.requireNonNull(entry.getKey(), "A parameter name"), entry.getValue());
        }
        return new Statement(mql, Collections.unmodifiableMap(copy));
    }

    /** A builder of a statement from text, names and values. */
    public static Builder builder() {
        return new Builder();
    }

    /** The statement's text. */
    public String text() {
        return text;
    }

    /** Its parameters by name, without the {@code @}, in the order they were bound. */
    public Map<String, @Nullable Object> parameters() {
        return parameters;
    }

    @Override
    public String toString() {
        return text + (parameters.isEmpty() ? "" : " " + parameters.keySet());
    }

    /**
     * Composes a statement from MQL text, bracketed names and values bound as parameters, following the text through
     * MQL's lexical states so a value never lands where it would become text and a name always reads as the name. What
     * a {@code [} of the text opens, a name, an element marker or an array literal, is decided as MQL's lexer decides it
     * ({@code syntax.md}, "Square brackets: names and arrays"), so a value may be an array's element.
     */
    public static final class Builder {
        /** A binding in the order it was made: a named parameter, or a value and where in the text it stands. */
        private record Binding(
                @Nullable String name, int slot, @Nullable Object value) {}

        /** What a value stands for while the text is read: a parameter, whose name {@link #build} gives it. */
        private static final String PLACEHOLDER = "@";

        private final StringBuilder text = new StringBuilder();
        /** The text with {@link #PLACEHOLDER} where each value stands, which is read as the statement will be. */
        private final StringBuilder read = new StringBuilder();
        /** The scanner after the part of {@link #read} that later text cannot change. */
        private final MqlText.Scanner scanned = MqlText.scanner();

        private final List<Binding> bindings = new ArrayList<>();
        private final Set<String> named = new HashSet<>();
        /** Whether the text ends with a value, which text starting with a name's character would continue. */
        private boolean afterValue;
        /** The name the text ends with, closed by its {@code ]}, which text starting with {@code ]} would continue. */
        private @Nullable String afterName;

        private Builder() {}

        /**
         * Appends MQL text as written. The text is code the application wrote, never a value: a value goes in through
         * {@link #value(Object)}.
         *
         * @throws IllegalArgumentException when the text would continue the parameter or the name written just before
         *     it: one that starts with a letter, a digit, {@code _}, {@code @} or {@code $} after a value, or with
         *     {@code ]} after a name, which would read the name's {@code ]} and its own as one {@code ]} of the name
         */
        public Builder text(String mql) {
            Objects.requireNonNull(mql, "mql");
            if (mql.isEmpty()) {
                return this;
            }
            if (afterValue && MqlLexer.isNamePart(mql.codePointAt(0))) {
                throw new IllegalArgumentException("Text that starts with '" + mql.charAt(0)
                        + "' touches the parameter before it and would change its name.");
            }
            if (afterName != null && mql.charAt(0) == ']') {
                throw new IllegalArgumentException("Text that starts with ']' right after the name " + afterName
                        + " would continue it, since two ] in a row are one ] of the name: put a space between them.");
            }
            append(mql, mql);
            afterValue = false;
            afterName = null;
            return this;
        }

        /**
         * Appends a name, each part in brackets with each {@code ]} doubled and the parts joined by {@code .}, such as
         * {@code [Shop].[Orders]} or {@code [a]]b]}. After a {@code :}, where a {@code [} that begins as a value does
         * opens an array, the name is written in parentheses, {@code ([1st])}, a copy of the field.
         *
         * @throws IllegalArgumentException for a part MQL cannot read as a name, one that is empty, white space alone,
         *     holds NUL or is not well-formed UTF-16, or a name written where none can stand: inside a string literal, a
         *     bracketed name or a comment, or where a {@code [} opens an array anyway, where an element of an array
         *     literal begins or after {@code DEFAULT}, {@code VECTOR} or an array edit's {@code APPEND}, {@code INSERT}
         *     or {@code REPLACE}
         */
        public Builder name(String... parts) {
            if (parts.length == 0) {
                throw new IllegalArgumentException("A name has at least one part.");
            }
            StringBuilder written = new StringBuilder();
            for (int index = 0; index < parts.length; index++) {
                if (index > 0) {
                    written.append('.');
                }
                written.append(MqlText.bracket(Objects.requireNonNull(parts[index], "A name's part")));
            }
            MqlText.At at = at(written);
            requireCode("A name", at);
            String appended = written.toString();
            @Nullable String closed = appended;
            if (at.kind() == MqlText.Kind.ARRAY) {
                if (!at.afterColon()) {
                    throw new IllegalArgumentException("A name cannot stand where a [ opens an array: where an element "
                            + "of an array literal begins, or after DEFAULT, VECTOR or an array edit's APPEND, INSERT or "
                            + "REPLACE.");
                }
                appended = "(" + appended + ")";
                closed = null;
            }
            append(appended, appended);
            afterValue = false;
            afterName = closed;
            return this;
        }

        /**
         * Appends a value as the next parameter, {@code @p1}, {@code @p2} and on, numbered when the statement is built:
         * the numbering skips every parameter the template's text uses and every parameter bound by name.
         *
         * @throws IllegalArgumentException for a value inside a string literal, a bracketed name or a comment, or
         *     touching a name or the value before it
         */
        public Builder value(@Nullable Object value) {
            requireCode("A value", at(PLACEHOLDER));
            if (afterValue) {
                throw new IllegalArgumentException("A value right after another would touch it.");
            }
            if (!text.isEmpty() && MqlLexer.isNamePart(text.codePointBefore(text.length()))) {
                throw new IllegalArgumentException(
                        "A value right after '" + text.charAt(text.length() - 1) + "' touches a name.");
            }
            bindings.add(new Binding(null, text.length(), value));
            append("", PLACEHOLDER);
            afterValue = true;
            afterName = null;
            return this;
        }

        /**
         * Binds a named parameter that the text refers to as {@code @name}.
         *
         * @throws IllegalArgumentException for a name already bound
         */
        public Builder parameter(String name, @Nullable Object value) {
            Objects.requireNonNull(name, "name");
            if (name.isEmpty() || name.startsWith("@")) {
                throw new IllegalArgumentException("A parameter's name is not empty and goes without its @.");
            }
            if (!named.add(name)) {
                throw new IllegalArgumentException("The parameter @" + name + " is already bound.");
            }
            bindings.add(new Binding(name, -1, value));
            return this;
        }

        /**
         * The statement, each value named {@code @p1}, {@code @p2} and on in the order the values were appended,
         * skipping every parameter the text writes in its code, outside strings, names and comments, and every
         * parameter bound by name.
         *
         * @throws IllegalArgumentException for text that ends inside a string literal, a bracketed name or a block
         *     comment
         */
        public Statement build() {
            MqlText.Scan scan = MqlText.scan(read);
            if (scan.end() != MqlText.State.CODE && scan.end() != MqlText.State.LINE_COMMENT) {
                throw new IllegalArgumentException(
                        "The statement ends inside " + scan.end().description() + ".");
            }
            Set<String> taken = new HashSet<>(named);
            taken.addAll(scan.parameters());
            Map<String, @Nullable Object> parameters = new LinkedHashMap<>();
            StringBuilder written = new StringBuilder();
            int from = 0;
            int next = 1;
            for (Binding binding : bindings) {
                String name = binding.name();
                if (name == null) {
                    do {
                        name = "p" + next++;
                    } while (taken.contains(name));
                    taken.add(name);
                    written.append(text, from, binding.slot()).append('@').append(name);
                    from = binding.slot();
                }
                parameters.put(name, binding.value());
            }
            written.append(text, from, text.length());
            return new Statement(written.toString(), Collections.unmodifiableMap(parameters));
        }

        private void append(String toText, String toRead) {
            text.append(toText);
            read.append(toRead);
            scanned.advance(read);
        }

        /** Where the end of the text lies once {@code probe}, what is about to be appended, follows it. */
        private MqlText.At at(CharSequence probe) {
            return scanned.at(new Joined(read, probe), read.length());
        }

        private static void requireCode(String what, MqlText.At at) {
            if (at.state() != MqlText.State.CODE) {
                throw new IllegalArgumentException(
                        what + " cannot stand inside " + at.state().description() + ", where it would become text.");
            }
        }

        /** Two texts read as one, without copying either. */
        private record Joined(CharSequence first, CharSequence second) implements CharSequence {
            @Override
            public int length() {
                return first.length() + second.length();
            }

            @Override
            public char charAt(int index) {
                return index < first.length() ? first.charAt(index) : second.charAt(index - first.length());
            }

            @Override
            public CharSequence subSequence(int start, int end) {
                return new StringBuilder(end - start).append(this, start, end);
            }

            @Override
            public String toString() {
                return first.toString() + second;
            }
        }
    }
}
