import java.io.Serializable;
public class Test {
    public static void main(String[] args) {
        Object sa = new String[0];
        Object ia = new int[0];
        if (!(sa instanceof Object[]) || !(sa instanceof CharSequence[]) || !(sa instanceof Cloneable) || !(sa instanceof Serializable)) {
            throw new AssertionError("ref array subtyping");
        }
        if ((ia instanceof Object[]) || !(ia instanceof Cloneable) || !(ia instanceof Serializable)) {
            throw new AssertionError("prim array subtyping");
        }
        if (null instanceof Object) throw new AssertionError("null instanceof");
        System.out.println("JLS.15.20.INSTANCEOF_ARRAY_SUBTYPING passed");
    }
}
