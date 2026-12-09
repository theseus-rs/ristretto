import java.util.ArrayList;
import java.util.Collections;
import java.util.List;

public class Test {
    public static class Outer {
        public static class Inner {
            public static class Deep {}
        }
        private static class PrivateInner {}
    }

    private static String formatMembers(Class<?> cls) {
        Class<?>[] members = cls.getNestMembers();
        String host = members[0].getName();
        List<String> rest = new ArrayList<>();
        for (int i = 1; i < members.length; i++) {
            rest.add(members[i].getName());
        }
        Collections.sort(rest);
        return "host=" + host + "|count=" + members.length + "|rest=" + rest;
    }

    public static void main(String[] args) {
        System.out.println("OUTER_HOST:" + Outer.class.getNestHost().getName());
        System.out.println("INNER_HOST:" + Outer.Inner.class.getNestHost().getName());
        System.out.println("DEEP_HOST:" + Outer.Inner.Deep.class.getNestHost().getName());
        String fromHost = formatMembers(Test.class);
        String fromOuter = formatMembers(Outer.class);
        String fromInner = formatMembers(Outer.Inner.class);
        String fromDeep = formatMembers(Outer.Inner.Deep.class);
        System.out.println("FROM_HOST:" + fromHost);
        System.out.println("EQUAL_OUTER:" + fromHost.equals(fromOuter));
        System.out.println("EQUAL_INNER:" + fromHost.equals(fromInner));
        System.out.println("EQUAL_DEEP:" + fromHost.equals(fromDeep));
    }
}
