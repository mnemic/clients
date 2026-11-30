// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client.internal.protocol;

import java.util.ArrayList;
import java.util.Arrays;
import java.util.HashSet;
import java.util.List;
import java.util.Locale;
import java.util.Set;
import org.jspecify.annotations.Nullable;

/**
 * MQL statement text as a client reads it without parsing it ({@code MqlReference/syntax.md}): a bracketed name is
 * {@code [}, the name with each {@code ]} doubled, and {@code ]}, inside which every other character stands for itself
 * ("Characters in a bracketed name"), and a {@code [} opens a name, an element marker or an array literal by the five
 * rules of "Square brackets: names and arrays", decided from the tokens before it and, after a {@code :}, the start of
 * the text after it. The statement builder places names and values by these rules, the code generator writes and reads
 * names by them, and {@code names.json} of the kit holds them to the reference implementation. It is the one scanner of
 * MQL text in the client: the operation name telemetry reports and the subscribe check read a statement's
 * {@link #leadingWord} through it, so a comment ends and nests the same way wherever the client reads one, which
 * {@code MqlTextOwnerTest} holds every module to.
 */
public final class MqlText {
    private MqlText() {}

    // Names

    /**
     * The rule a name breaks where MQL text cannot hold it, or {@code null}: {@code empty}, {@code nul} for a name
     * holding NUL, {@code utf-16} for one that is not well-formed UTF-16, and {@code white-space} for one of white
     * space alone, Unicode's White_Space as {@link Text#isWhiteSpace} has it. Every other name is written, {@code [},
     * {@code ]} and {@code '} included.
     */
    public static @Nullable String unwritable(String name) {
        if (name.isEmpty()) {
            return "empty";
        }
        if (name.indexOf('\0') >= 0) {
            return "nul";
        }
        if (!wellFormed(name)) {
            return "utf-16";
        }
        return Text.isBlank(name) ? "white-space" : null;
    }

    /**
     * A name as MQL text writes it: {@code [}, the name with each {@code ]} doubled, and {@code ]}, such as
     * {@code [O'Brien]}, {@code [a]]b]} and {@code []]]}.
     *
     * @throws IllegalArgumentException for a name {@link #unwritable} refuses, naming the rule
     */
    public static String bracket(String name) {
        String rule = unwritable(name);
        if (rule != null) {
            throw new IllegalArgumentException(describe(name) + " cannot be written in brackets in MQL: "
                    + switch (rule) {
                        case "empty" -> "it is empty.";
                        case "nul" -> "it holds NUL.";
                        case "utf-16" -> "it holds a lone surrogate.";
                        default -> "it is white space alone.";
                    });
        }
        StringBuilder written = new StringBuilder(name.length() + 2).append('[');
        for (int index = 0; index < name.length(); index++) {
            char each = name.charAt(index);
            written.append(each);
            if (each == ']') {
                written.append(']');
            }
        }
        return written.append(']').toString();
    }

    /**
     * The rule text breaks as one bracketed name, or {@code null} when it is one: {@code unopened}, it does not start
     * with {@code [}; {@code unclosed}, it ends before a {@code ]} that no other {@code ]} follows; {@code trailing},
     * the name closes before the text ends; {@code white-space}, the name is white space alone; {@code nul}, it holds
     * NUL; {@code utf-16}, it is not well-formed UTF-16.
     */
    public static @Nullable String unreadable(String text) {
        int end = nameEnd(text, 0);
        if (end < 0) {
            return end == UNOPENED ? "unopened" : "unclosed";
        }
        if (end != text.length()) {
            return "trailing";
        }
        return unwritable(name(text, 0, end));
    }

    /**
     * The names of text written as bracketed names joined by {@code .}, such as {@code [Shop].[Orders]}, or
     * {@code [Sales [EU]]].[a]]b]} for {@code Sales [EU]} and {@code a]b}; a {@code ].[} inside a name never splits it.
     *
     * @throws IllegalArgumentException for text that is not such names, naming the rule {@link #unreadable} gives
     */
    public static List<String> readNames(String text) {
        List<String> names = new ArrayList<>(2);
        int at = 0;
        while (true) {
            int end = nameEnd(text, at);
            String rule = end == UNOPENED ? "unopened" : end < 0 ? "unclosed" : null;
            String name = end < 0 ? "" : name(text, at, end);
            if (rule == null) {
                rule = unwritable(name);
            }
            if (rule == null && end < text.length() && (text.charAt(end) != '.' || end + 1 == text.length())) {
                rule = "trailing";
            }
            if (rule != null) {
                throw new IllegalArgumentException(
                        "'" + text + "' is not bracketed names joined by '.' (" + rule + ").");
            }
            names.add(name);
            if (end == text.length()) {
                return List.copyOf(names);
            }
            at = end + 1;
        }
    }

    private static final int UNOPENED = -2;

    /**
     * The offset just past the {@code ]} that closes the name whose {@code [} is at {@code at}: two {@code ]} in a row
     * stand for one of the name, and the first that no other follows closes it. {@code -1} when the text ends first,
     * {@link #UNOPENED} when no {@code [} is there.
     */
    private static int nameEnd(CharSequence text, int at) {
        if (at >= text.length() || text.charAt(at) != '[') {
            return UNOPENED;
        }
        int index = at + 1;
        while (index < text.length()) {
            if (text.charAt(index) == ']') {
                if (index + 1 < text.length() && text.charAt(index + 1) == ']') {
                    index += 2;
                    continue;
                }
                return index + 1;
            }
            index++;
        }
        return -1;
    }

    /** The name of the bracketed text from {@code at} to {@code end}, each doubled {@code ]} read as one. */
    private static String name(String text, int at, int end) {
        String body = text.substring(at + 1, end - 1);
        return body.indexOf(']') < 0 ? body : body.replace("]]", "]");
    }

    private static boolean wellFormed(String text) {
        for (int index = 0; index < text.length(); index++) {
            char unit = text.charAt(index);
            if (Character.isHighSurrogate(unit)
                    && index + 1 < text.length()
                    && Character.isLowSurrogate(text.charAt(index + 1))) {
                index++;
            } else if (Character.isSurrogate(unit)) {
                return false;
            }
        }
        return true;
    }

    /** A name as a message names it: in brackets where it can be, otherwise quoted. */
    private static String describe(String name) {
        return unwritable(name) == null ? bracket(name) : "The name '" + name.replace("\0", "\\0") + "'";
    }

    // What a [ opens

    /** What a {@code [} opens: a bracketed name, the element marker {@code []} of a field path, or an array literal. */
    public enum Kind {
        NAME,
        ELEMENT,
        ARRAY
    }

    /**
     * A {@code [} of statement text outside its strings, comments and names: its offset, what it opens, and the offset
     * just past what it opens, the name's closing {@code ]}, the marker's {@code ]} or the array's; {@code -1} for a
     * construct still open where the text ends. Offsets count UTF-16 code units.
     */
    public record Open(int at, int end, Kind kind) {}

    /** The lexical construct an offset of statement text lies in. */
    public enum State {
        CODE("code"),
        STRING("a string literal"),
        NAME("a bracketed name"),
        LINE_COMMENT("a line comment"),
        BLOCK_COMMENT("a block comment");

        private final String description;

        State(String description) {
            this.description = description;
        }

        /** The construct, as a message names it. */
        public String description() {
            return description;
        }
    }

    /**
     * Where an offset of the text lies: the construct, and, when a {@code [} stands there in code, what it opens and
     * whether a {@code :} comes before it.
     */
    public record At(State state, @Nullable Kind kind, boolean afterColon) {}

    /**
     * Statement text read whole: what each {@code [} opens, in order, the construct the text ends inside, and the
     * names of the parameters its code writes, {@code @name} outside strings, comments and names.
     */
    public record Scan(List<Open> opens, State end, Set<String> parameters) {}

    /** Reads statement text whole. */
    public static Scan scan(CharSequence text) {
        Scanner scanner = new Scanner(true);
        scanner.run(text, true, -1);
        List<Open> opens = new ArrayList<>(scanner.opens.size());
        for (Opened open : scanner.opens) {
            opens.add(new Open(open.at, open.end, open.kind));
        }
        return new Scan(List.copyOf(opens), scanner.end, Set.copyOf(scanner.parameters));
    }

    /** A scanner at the start of statement text. */
    public static Scanner scanner() {
        return new Scanner(false);
    }

    /**
     * The offset of the first token of statement text, past what MQL skips between tokens: U+0020 and U+0009 to U+000D
     * and no other white space, {@code --} line comments, which a line feed or a carriage return ends, and block
     * comments, nested; the text's length when it holds no token, as text of comments alone or one that ends inside a
     * block comment.
     */
    public static int firstToken(CharSequence text) {
        Scanner scanner = new Scanner(false);
        scanner.leading = true;
        scanner.run(text, true, -1);
        return scanner.position;
    }

    /**
     * Text without the white space MQL skips between tokens at its start and its end, U+0020 and U+0009 to U+000D
     * alone, so a statement the client trims loses only what the server would skip and keeps every character the
     * server reads as a token, a no-break space or a U+3000 among them.
     */
    public static String strip(String text) {
        int start = 0;
        int end = text.length();
        while (start < end && isMqlWhiteSpace(text.charAt(start))) {
            start++;
        }
        while (end > start && isMqlWhiteSpace(text.charAt(end - 1))) {
            end--;
        }
        return text.substring(start, end);
    }

    /**
     * The word statement text begins with, as it writes it: its {@link #firstToken first token} where that is a word,
     * a run of ASCII letters, digits and {@code _} that begins with a letter or {@code _}, such as {@code subscribe} or
     * {@code SUBSCRIBE1}; {@code null} when its first token is no word or it holds none. The operation name telemetry
     * reports and the keyword that marks a {@code SUBSCRIBE} are read from it.
     */
    public static @Nullable String leadingWord(CharSequence text) {
        int start = firstToken(text);
        if (start == text.length() || !isWordStart(text.charAt(start))) {
            return null;
        }
        return text.subSequence(start, wordEnd(text, start)).toString();
    }

    // The tokens the bracket rules turn on, as the reference implementation's MqlBracketCue names them.
    private static final int NONE = 0;
    private static final int OTHER = 1;
    private static final int LEFT_PAREN = 2;
    private static final int RIGHT_PAREN = 3;
    private static final int COMMA = 4;
    private static final int COLON = 5;
    private static final int DEFAULT_WORD = 6;
    private static final int VECTOR_WORD = 7;
    private static final int EDIT_VERB = 8;
    private static final int ARRAY_OPEN = 9;
    private static final int ARRAY_CLOSE = 10;

    /** The words with which an array element can begin, which after {@code :} make a {@code [} open an array. */
    private static final Set<String> VALUE_WORDS =
            Set.of("TRUE", "FALSE", "NULL", "DEFAULT", "NOW", "PIN", "VECTOR", "SUBTYPE");

    /**
     * Reads statement text token by token, as MQL's lexer does, and decides at each {@code [} what it opens: inside an
     * array right after its {@code [} or a comma, after {@code DEFAULT} or {@code VECTOR}, and after {@code APPEND},
     * {@code INSERT} or {@code REPLACE} that follows {@code (} or a comma, an array; after {@code :} an array where the
     * text after it, past the white space MQL skips, begins as a value does; anywhere else {@code []} before anything
     * but another {@code ]} is an element marker and every other {@code [} a name. A {@code ]} closes the innermost open
     * construct where that is an array, and a {@code )} where that is a {@code (}.
     *
     * <p>{@link #advance} reads only as far as later text cannot change, so a builder reads each part of its text once;
     * {@link #at} reads a copy to the end of text that a probe completes, the value or the name about to be appended.
     */
    public static final class Scanner {
        private int position;
        private int p1 = NONE;
        private int p2 = NONE;
        private boolean[] arrays = new boolean[8];
        private int[] openIndexes = new int[8];
        private int depth;
        private State end = State.CODE;
        private final boolean recording;
        private final List<Opened> opens = new ArrayList<>();
        private final Set<String> parameters = new HashSet<>();

        private int stop = -1;
        private @Nullable State stopState;
        private @Nullable Kind stopKind;
        private boolean stopAfterColon;

        /** Whether the scanner stops before the first token, for {@link #firstToken}. */
        private boolean leading;

        private Scanner(boolean recording) {
            this.recording = recording;
        }

        private Scanner copy() {
            Scanner copy = new Scanner(false);
            copy.position = position;
            copy.p1 = p1;
            copy.p2 = p2;
            copy.arrays = arrays.clone();
            copy.openIndexes = openIndexes.clone();
            copy.depth = depth;
            return copy;
        }

        /**
         * Reads text on from where the scanner stands, as far as text beyond its end cannot change what it read: the
         * scanner stops before a token that more text could lengthen or a {@code [} whose meaning the text after it
         * decides.
         */
        public void advance(CharSequence text) {
            run(text, false, -1);
        }

        /** Where {@code stop} lies in text, read on from where the scanner stands to its end, which ends the text. */
        public At at(CharSequence text, int stop) {
            Scanner copy = copy();
            copy.run(text, true, stop);
            State state = copy.stopState;
            return new At(state == null ? copy.end : state, copy.stopKind, copy.stopAfterColon);
        }

        private void run(CharSequence text, boolean complete, int stop) {
            this.stop = stop;
            int length = text.length();
            while (position < length) {
                int at = position;
                if (stop >= 0 && stopState == null && at >= stop) {
                    stopState = State.CODE;
                }
                char current = text.charAt(at);
                char next = at + 1 < length ? text.charAt(at + 1) : '\0';
                boolean last = at + 1 >= length;
                if (leading
                        && !isMqlWhiteSpace(current)
                        && !(current == '-' && next == '-')
                        && !(current == '/' && next == '*')) {
                    // The first token begins here: what comes before it is white space and comments alone.
                    return;
                }
                if (isMqlWhiteSpace(current)) {
                    position++;
                } else if (current == '\'') {
                    if (!string(text, at, complete)) {
                        return;
                    }
                } else if (current == '-' && (next == '-' || (last && !complete))) {
                    if (last || !lineComment(text, at, complete)) {
                        return;
                    }
                } else if (current == '/' && (next == '*' || (last && !complete))) {
                    if (last || !blockComment(text, at, complete)) {
                        return;
                    }
                } else if (current == '[') {
                    if (!bracket(text, at, complete)) {
                        return;
                    }
                } else if (current == ']') {
                    if (depth > 0 && arrays[depth - 1]) {
                        int index = openIndexes[depth - 1];
                        if (index >= 0) {
                            opens.get(index).end = at + 1;
                        }
                        observe(ARRAY_CLOSE);
                    } else {
                        observe(OTHER);
                    }
                    position++;
                } else if (current == '(' || current == ')' || current == ',' || current == ':') {
                    observe(
                            switch (current) {
                                case '(' -> LEFT_PAREN;
                                case ')' -> RIGHT_PAREN;
                                case ',' -> COMMA;
                                default -> COLON;
                            });
                    position++;
                } else if (current == '@') {
                    int wordEnd = wordEnd(text, at + 1);
                    if (wordEnd == length && !complete) {
                        return;
                    }
                    if (recording && wordEnd > at + 1) {
                        parameters.add(text.subSequence(at + 1, wordEnd).toString());
                    }
                    observe(OTHER);
                    position = wordEnd;
                } else if (isWordStart(current)) {
                    int wordEnd = wordEnd(text, at);
                    if (wordEnd == length && !complete) {
                        return;
                    }
                    observe(cueOfWord(text.subSequence(at, wordEnd).toString()));
                    position = wordEnd;
                } else if (isAsciiDigit(current)) {
                    int numberEnd = digitsEnd(text, at);
                    if (numberEnd + 1 < length
                            && text.charAt(numberEnd) == '.'
                            && isAsciiDigit(text.charAt(numberEnd + 1))) {
                        numberEnd = digitsEnd(text, numberEnd + 1);
                    }
                    if (!complete
                            && (numberEnd == length || (numberEnd + 1 == length && text.charAt(numberEnd) == '.'))) {
                        return;
                    }
                    observe(OTHER);
                    position = numberEnd;
                } else {
                    observe(OTHER);
                    position += Character.isHighSurrogate(current) && Character.isLowSurrogate(next) ? 2 : 1;
                }
            }
            if (stop >= 0 && stopState == null && position >= stop) {
                stopState = State.CODE;
            }
        }

        /** Records that the construct of the given state spans from {@code start} to {@code end}, exclusive. */
        private void spans(State state, int start, int end, boolean closed) {
            if (stop >= 0 && stopState == null && start < stop && (stop < end || !closed)) {
                stopState = state;
            }
        }

        private boolean string(CharSequence text, int at, boolean complete) {
            int length = text.length();
            int index = at + 1;
            while (index < length) {
                if (text.charAt(index) == '\'') {
                    if (index + 1 < length && text.charAt(index + 1) == '\'') {
                        index += 2;
                        continue;
                    }
                    if (index + 1 == length && !complete) {
                        return false;
                    }
                    spans(State.STRING, at, index + 1, true);
                    observe(OTHER);
                    position = index + 1;
                    return true;
                }
                index++;
            }
            if (!complete) {
                return false;
            }
            spans(State.STRING, at, length, false);
            end = State.STRING;
            position = length;
            return true;
        }

        private boolean lineComment(CharSequence text, int at, boolean complete) {
            int length = text.length();
            int index = at + 2;
            while (index < length && text.charAt(index) != '\n' && text.charAt(index) != '\r') {
                index++;
            }
            if (index == length) {
                if (!complete) {
                    return false;
                }
                end = State.LINE_COMMENT;
            }
            // Text put at the line's end, before its terminator, is still in the comment.
            spans(State.LINE_COMMENT, at, index + 1, true);
            position = index;
            return true;
        }

        private boolean blockComment(CharSequence text, int at, boolean complete) {
            int length = text.length();
            int nesting = 1;
            int index = at + 2;
            while (index < length) {
                char current = text.charAt(index);
                char next = index + 1 < length ? text.charAt(index + 1) : '\0';
                if (current == '/' && next == '*') {
                    nesting++;
                    index += 2;
                } else if (current == '*' && next == '/') {
                    index += 2;
                    if (--nesting == 0) {
                        spans(State.BLOCK_COMMENT, at, index, true);
                        position = index;
                        return true;
                    }
                } else {
                    index++;
                }
            }
            if (!complete) {
                return false;
            }
            spans(State.BLOCK_COMMENT, at, length, false);
            end = State.BLOCK_COMMENT;
            position = length;
            return true;
        }

        private static final int UNDECIDED = -1;

        private boolean bracket(CharSequence text, int at, boolean complete) {
            Kind kind = classify(text, at, complete);
            if (kind == null) {
                return false;
            }
            int length = text.length();
            if (kind == Kind.NAME) {
                int nameEnd = nameEnd(text, at);
                if (nameEnd < 0 || (nameEnd == length && !complete)) {
                    if (!complete) {
                        return false;
                    }
                    record(at, -1, Kind.NAME);
                    spans(State.NAME, at, length, false);
                    end = State.NAME;
                    position = length;
                    return true;
                }
                record(at, nameEnd, Kind.NAME);
                spans(State.NAME, at, nameEnd, true);
                observe(OTHER);
                position = nameEnd;
            } else if (kind == Kind.ELEMENT) {
                record(at, at + 2, Kind.ELEMENT);
                observe(OTHER);
                position = at + 2;
            } else {
                int index = record(at, -1, Kind.ARRAY);
                if (depth == arrays.length) {
                    arrays = Arrays.copyOf(arrays, depth * 2);
                    openIndexes = Arrays.copyOf(openIndexes, depth * 2);
                }
                openIndexes[depth] = index;
                observe(ARRAY_OPEN);
                position = at + 1;
            }
            return true;
        }

        /** Notes a {@code [}: where it opens what it opens is the stop's, and the kit's record of it. */
        private int record(int at, int end, Kind kind) {
            if (at == stop) {
                stopKind = kind;
                stopAfterColon = p1 == COLON;
            }
            if (!recording) {
                return -1;
            }
            opens.add(new Opened(at, end, kind));
            return opens.size() - 1;
        }

        /**
         * What the {@code [} at {@code at} opens, by the first of the five rules that holds, or {@code null} where text
         * beyond the end could change it.
         */
        private @Nullable Kind classify(CharSequence text, int at, boolean complete) {
            if (depth > 0 && arrays[depth - 1] && (p1 == ARRAY_OPEN || p1 == COMMA)) {
                return Kind.ARRAY;
            }
            if (p1 == DEFAULT_WORD || p1 == VECTOR_WORD) {
                return Kind.ARRAY;
            }
            if (p1 == EDIT_VERB && (p2 == LEFT_PAREN || p2 == COMMA)) {
                return Kind.ARRAY;
            }
            int length = text.length();
            if (p1 == COLON) {
                int value = beginsLikeValue(text, at + 1, complete);
                return value == UNDECIDED ? null : value == 1 ? Kind.ARRAY : Kind.NAME;
            }
            if (at + 1 >= length || (text.charAt(at + 1) == ']' && at + 2 >= length)) {
                if (!complete) {
                    return null;
                }
                return at + 1 < length ? Kind.ELEMENT : Kind.NAME;
            }
            return text.charAt(at + 1) == ']' && text.charAt(at + 2) != ']' ? Kind.ELEMENT : Kind.NAME;
        }

        /**
         * Whether the text from {@code start}, just after a {@code [}, begins as a value does, past U+0020 and U+0009 to
         * U+000D and no other white space: {@code 1} when it does, {@code 0} when not, {@link #UNDECIDED} where more
         * text could tell.
         */
        private static int beginsLikeValue(CharSequence text, int start, boolean complete) {
            int length = text.length();
            int index = start;
            while (index < length && isMqlWhiteSpace(text.charAt(index))) {
                index++;
            }
            if (index >= length) {
                return complete ? 0 : UNDECIDED;
            }
            char first = text.charAt(index);
            if (first == ']' || first == '[' || first == '(' || first == '\'' || first == '@' || isAsciiDigit(first)) {
                return 1;
            }
            if (first == '-' || first == '/') {
                if (index + 1 >= length) {
                    return complete ? 0 : UNDECIDED;
                }
                char second = text.charAt(index + 1);
                return (first == '-' ? isAsciiDigit(second) || second == '-' : second == '*') ? 1 : 0;
            }
            if (!isAsciiLetter(first)) {
                return 0;
            }
            int wordEnd = wordEnd(text, index);
            if (wordEnd == length && !complete) {
                return UNDECIDED;
            }
            String word = text.subSequence(index, wordEnd).toString().toUpperCase(Locale.ROOT);
            return VALUE_WORDS.contains(word) ? 1 : 0;
        }

        /** Records a token the bracket rules read, opening or closing a construct as it does. */
        private void observe(int cue) {
            switch (cue) {
                case LEFT_PAREN -> {
                    if (depth == arrays.length) {
                        arrays = Arrays.copyOf(arrays, depth * 2);
                        openIndexes = Arrays.copyOf(openIndexes, depth * 2);
                    }
                    arrays[depth] = false;
                    openIndexes[depth] = -1;
                    depth++;
                }
                case ARRAY_OPEN -> {
                    arrays[depth] = true;
                    depth++;
                }
                case RIGHT_PAREN -> {
                    if (depth > 0 && !arrays[depth - 1]) {
                        depth--;
                    }
                }
                case ARRAY_CLOSE -> depth--;
                default -> {}
            }
            p2 = p1;
            p1 = cue;
        }
    }

    /** A {@code [} the kit's record of a scan holds, whose end an array's {@code ]} gives later. */
    private static final class Opened {
        final int at;
        int end;
        final Kind kind;

        Opened(int at, int end, Kind kind) {
            this.at = at;
            this.end = end;
            this.kind = kind;
        }
    }

    /** The cue of a word: {@code DEFAULT}, {@code VECTOR} and the array edit verbs in any case, every other word none. */
    private static int cueOfWord(String word) {
        String upper = word.toUpperCase(Locale.ROOT);
        return switch (upper) {
            case "DEFAULT" -> DEFAULT_WORD;
            case "VECTOR" -> VECTOR_WORD;
            case "APPEND", "INSERT", "REPLACE" -> EDIT_VERB;
            default -> OTHER;
        };
    }

    /** The end of the run of ASCII letters, digits and {@code _} from {@code start}, as MQL's words and parameters run. */
    private static int wordEnd(CharSequence text, int start) {
        int index = start;
        while (index < text.length()) {
            char current = text.charAt(index);
            if (!isAsciiLetter(current) && !isAsciiDigit(current) && current != '_') {
                break;
            }
            index++;
        }
        return index;
    }

    private static int digitsEnd(CharSequence text, int start) {
        int index = start;
        while (index < text.length() && isAsciiDigit(text.charAt(index))) {
            index++;
        }
        return index;
    }

    private static boolean isAsciiLetter(char character) {
        return (character >= 'A' && character <= 'Z') || (character >= 'a' && character <= 'z');
    }

    /** Whether a character begins a word of MQL, a keyword or a bare identifier: an ASCII letter or {@code _}. */
    private static boolean isWordStart(char character) {
        return isAsciiLetter(character) || character == '_';
    }

    private static boolean isAsciiDigit(char character) {
        return character >= '0' && character <= '9';
    }

    /** White space MQL skips between tokens: U+0020 and U+0009 to U+000D, and no other. */
    private static boolean isMqlWhiteSpace(char character) {
        return character == ' ' || (character >= '\t' && character <= '\r');
    }
}
