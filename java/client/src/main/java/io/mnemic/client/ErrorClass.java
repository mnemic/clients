// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client;

import org.jspecify.annotations.Nullable;

/** The class of an error the server reports: what kind of failure it is, and whether running it again can help. */
public enum ErrorClass {
    /** The request is wrong: an invalid statement, a constraint violation, a missing privilege. */
    USER(0, "User"),
    /** Temporary contention or backpressure; back off and retry. */
    TRANSIENT(1, "Transient"),
    /** A write conflict between transactions; retry the whole transaction. */
    CONFLICT(2, "Conflict"),
    /** The statement was cancelled, or the session was terminated. */
    CANCELLATION(3, "Cancellation"),
    /** A schema or constraint validation failure. */
    VALIDATION(4, "Validation"),
    /** A memory, disk or connection budget was exceeded; may pass under lower load. */
    RESOURCE_PRESSURE(5, "ResourcePressure"),
    /** Proven corruption of stored data. */
    STRUCTURAL_CORRUPTION(6, "StructuralCorruption"),
    /** An engine invariant broke; a defect of the server. */
    CONTRACT_VIOLATION(7, "ContractViolation"),
    /** A plugin hook failed or timed out. */
    PLUGIN_FAULT(8, "PluginFault"),
    /** A failure no other class covers. */
    INTERNAL(9, "Internal");

    private final int wireByte;
    private final String mqlName;

    ErrorClass(int wireByte, String mqlName) {
        this.wireByte = wireByte;
        this.mqlName = mqlName;
    }

    /** The byte that carries the class on the wire. */
    public int wireByte() {
        return wireByte;
    }

    /** The class's name as the manual and telemetry spell it, such as {@code ResourcePressure}. */
    public String mqlName() {
        return mqlName;
    }

    /**
     * Whether a transaction that failed with an error of this class is worth running again: {@code Transient},
     * {@code Conflict} and {@code ResourcePressure}, decided by the class alone.
     */
    public boolean isRetryable() {
        return this == TRANSIENT || this == CONFLICT || this == RESOURCE_PRESSURE;
    }

    /** The class a wire byte names, or {@code null} for a byte no class has. */
    public static @Nullable ErrorClass ofWireByte(int value) {
        for (ErrorClass errorClass : values()) {
            if (errorClass.wireByte == value) {
                return errorClass;
            }
        }
        return null;
    }
}
