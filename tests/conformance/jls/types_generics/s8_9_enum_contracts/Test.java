import java.util.*;
public class Test {
    enum Op {
        ADD { int apply(int a, int b) { return a + b; } },
        SUB { int apply(int a, int b) { return a - b; } };
        abstract int apply(int a, int b);
    }
    public static void main(String[] args) {
        if (Op.values().length != 2 || Op.valueOf("SUB").ordinal() != 1) throw new AssertionError("enum metadata");
        if (Op.ADD.apply(7, 3) != 10 || Op.SUB.apply(7, 3) != 4) throw new AssertionError("enum body");
        EnumSet<Op> set = EnumSet.allOf(Op.class);
        EnumMap<Op, String> map = new EnumMap<Op, String>(Op.class);
        map.put(Op.ADD, "+");
        if (set.size() != 2 || !"+".equals(map.get(Op.ADD))) throw new AssertionError("enum collections");
        System.out.println("JLS.8.9.ENUM_CONTRACTS passed");
    }
}
