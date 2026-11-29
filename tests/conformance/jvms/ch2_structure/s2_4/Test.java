import java.io.Serializable;
public class Test {
    public static void main(String[] args) {
        Object arr = new String[2];
        if (!(arr instanceof Object) || !(arr instanceof Cloneable) || !(arr instanceof Serializable)) {
            throw new AssertionError("array supertypes");
        }
        if (arr.getClass().getSuperclass() != Object.class) throw new AssertionError("array superclass");
        Object prim = new int[2];
        if (!(prim instanceof Cloneable) || !(prim instanceof Serializable)) {
            throw new AssertionError("primitive array supertypes");
        }
        System.out.println("JVMS.2.4 passed");
    }
}
