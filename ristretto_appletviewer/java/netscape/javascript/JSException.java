package netscape.javascript;

/**
 * Clean-room LiveConnect exception thrown when JavaScript bridge evaluation fails.
 */
public class JSException extends RuntimeException {
    public static final int EXCEPTION_TYPE_EMPTY = -1;
    public static final int EXCEPTION_TYPE_VOID = 0;
    public static final int EXCEPTION_TYPE_OBJECT = 1;
    public static final int EXCEPTION_TYPE_FUNCTION = 2;
    public static final int EXCEPTION_TYPE_STRING = 3;
    public static final int EXCEPTION_TYPE_NUMBER = 4;
    public static final int EXCEPTION_TYPE_BOOLEAN = 5;
    public static final int EXCEPTION_TYPE_ERROR = 6;

    protected String message;
    protected String filename;
    protected int lineno;
    protected String source;
    protected int tokenIndex;
    private int wrappedExceptionType = EXCEPTION_TYPE_EMPTY;
    private Object wrappedException;

    public JSException() {
        super();
    }

    public JSException(String s) {
        super(s);
        this.message = s;
    }

    public JSException(String s, String filename, int lineno, String source, int tokenIndex) {
        super(s);
        this.message = s;
        this.filename = filename;
        this.lineno = lineno;
        this.source = source;
        this.tokenIndex = tokenIndex;
    }

    public JSException(int wrappedExceptionType, Object wrappedException) {
        super(wrappedException != null ? wrappedException.toString() : "JSException");
        this.wrappedExceptionType = wrappedExceptionType;
        this.wrappedException = wrappedException;
    }

    public int getWrappedExceptionType() {
        return wrappedExceptionType;
    }

    public Object getWrappedException() {
        return wrappedException;
    }
}
