package lib.api;

public class InternalAccess {
    public static Class<?> internalClass() {
        return lib.internal.Hidden.class;
    }
}
