package netscape.javascript;

import java.applet.Applet;

/**
 * Clean-room LiveConnect {@code netscape.javascript.JSObject} implementation backed by Ristretto
 * VM intrinsics (active in web/host environments with a {@code JsBridge}, and throwing
 * {@link JSException} when no JS host exists).
 */
public class JSObject {
    private final long handle;

    protected JSObject() {
        this.handle = 0L;
    }

    public JSObject(long handle) {
        this.handle = handle;
    }

    public long getHandle() {
        return handle;
    }

    public static JSObject getWindow(Applet applet) throws JSException {
        long h = jsGetWindow();
        if (h < 0L) {
            throw new JSException("JavaScript host bridge is not available in this environment");
        }
        return new JSObject(h);
    }

    public Object call(String methodName, Object... args) throws JSException {
        Object[] safeArgs = args != null ? args : new Object[0];
        return jsCall(handle, methodName, safeArgs);
    }

    public Object eval(String s) throws JSException {
        return jsEval(handle, s);
    }

    public Object getMember(String name) throws JSException {
        return jsGetMember(handle, name);
    }

    public void setMember(String name, Object value) throws JSException {
        jsSetMember(handle, name, value);
    }

    public void removeMember(String name) throws JSException {
        jsRemoveMember(handle, name);
    }

    public Object getSlot(int index) throws JSException {
        return jsGetSlot(handle, index);
    }

    public void setSlot(int index, Object value) throws JSException {
        jsSetSlot(handle, index, value);
    }

    @Override
    public String toString() {
        Object s = jsToString(handle);
        return s != null ? s.toString() : "JSObject(" + handle + ")";
    }

    @Override
    public boolean equals(Object obj) {
        if (this == obj) {
            return true;
        }
        if (!(obj instanceof JSObject)) {
            return false;
        }
        return this.handle == ((JSObject) obj).handle;
    }

    @Override
    public int hashCode() {
        return (int) (handle ^ (handle >>> 32));
    }

    private static native long jsGetWindow();

    private static native Object jsEval(long handle, String script);

    private static native Object jsCall(long handle, String method, Object[] args);

    private static native Object jsGetMember(long handle, String name);

    private static native void jsSetMember(long handle, String name, Object value);

    private static native void jsRemoveMember(long handle, String name);

    private static native Object jsGetSlot(long handle, int index);

    private static native void jsSetSlot(long handle, int index, Object value);

    private static native String jsToString(long handle);
}
