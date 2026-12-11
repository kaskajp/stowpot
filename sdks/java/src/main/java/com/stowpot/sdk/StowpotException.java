package com.stowpot.sdk;

import java.io.IOException;
import java.util.Optional;

/** An HTTP error returned by the Stowpot REST API. */
public final class StowpotException extends IOException {
    private static final long serialVersionUID = 1L;
    private final int status;
    private final String code;
    private final String field;

    StowpotException(int status, String code, String field, String message) {
        super(message == null ? "Stowpot returned HTTP " + status + "." : message);
        this.status = status;
        this.code = code;
        this.field = field;
    }

    /** Returns the HTTP response status. */
    public int status() {
        return status;
    }

    /** Returns the Stowpot error code when supplied. */
    public Optional<String> code() {
        return Optional.ofNullable(code);
    }

    /** Returns the rejected field key when supplied. */
    public Optional<String> field() {
        return Optional.ofNullable(field);
    }
}
