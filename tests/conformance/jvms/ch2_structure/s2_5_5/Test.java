import support.*;
public class Test {
    public static void main(String[] args) throws Exception {
        ClassBuilder a = ClassBuilder.of("PoolClassA");
        int idxA = a.cp().string("alpha");
        a.withMethod(9, "get", "()Ljava/lang/String;", 1, 0, c -> c.ldc(idxA).areturn());
        ClassBuilder b = ClassBuilder.of("PoolClassB");
        int idxB = b.cp().string("beta");
        b.withMethod(9, "get", "()Ljava/lang/String;", 1, 0, c -> c.ldc(idxB).areturn());
        if (idxA != idxB) throw new AssertionError("expected matching numeric pool index");
        MemoryLoader loader = new MemoryLoader();
        Class<?> ca = loader.define("PoolClassA", a.build());
        Class<?> cb = loader.define("PoolClassB", b.build());
        if (!"alpha".equals(ca.getMethod("get").invoke(null))
                || !"beta".equals(cb.getMethod("get").invoke(null))) {
            throw new AssertionError("per-class runtime constant pool isolation");
        }
        System.out.println("JVMS.2.5.5 passed");
    }
}
