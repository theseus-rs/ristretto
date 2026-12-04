package lib.api;

public class Targets {
    public static Class<?> closedClass() { return lib.closed.Secret.class; }
    public static Class<?> openedClass() { return lib.opened.OpenBean.class; }
    public static Class<?> qualClass() { return lib.qual.QualBean.class; }
}
