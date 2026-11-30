import java.lang.reflect.Method;
public class Test {
    static class Box<T> { T get() { return null; } }
    static class StrBox extends Box<String> { @Override String get() { return "hello"; } }
    public static void main(String[] args) {
        Box<String> b = new StrBox();
        if (!"hello".equals(b.get())) throw new AssertionError("bridge dispatch");
        boolean foundBridge = false;
        for (Method m : StrBox.class.getDeclaredMethods()) {
            if ("get".equals(m.getName()) && m.isBridge() && m.getReturnType() == Object.class) foundBridge = true;
        }
        if (!foundBridge) throw new AssertionError("bridge method missing");
        System.out.println("JLS.15.12.BRIDGE_COVARIANT passed");
    }
}
