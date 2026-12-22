import java.lang.reflect.Method;

public class Test {
    static class Base<T> {
        T transform(T input) {
            return input;
        }
    }

    static class StrSub extends Base<String> {
        @Override
        String transform(String input) {
            return "[" + input + "]";
        }
    }

    public static void main(String[] args) throws Exception {
        StrSub sub = new StrSub();
        Base<String> asBase = sub;
        @SuppressWarnings("rawtypes")
        Base raw = sub;
        int bridges = 0;
        for (Method m : StrSub.class.getDeclaredMethods()) {
            if (m.getName().equals("transform") && m.isBridge()) {
                bridges++;
            }
        }
        System.out.println("direct=" + sub.transform("x"));
        System.out.println("base=" + asBase.transform("y"));
        @SuppressWarnings("unchecked")
        Object rawRes = raw.transform("z");
        System.out.println("raw=" + rawRes);
        System.out.println("bridges=" + bridges);
    }
}
