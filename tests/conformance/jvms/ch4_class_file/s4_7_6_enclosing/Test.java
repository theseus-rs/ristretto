import java.lang.reflect.Modifier;
public class Test {
    public static class PublicInner {}
    private static final class PrivateFinalInner {}
    public static void main(String[] args) {
        if (PublicInner.class.getDeclaringClass() != Test.class || !"PublicInner".equals(PublicInner.class.getSimpleName())) {
            throw new AssertionError("PublicInner metadata");
        }
        int mods = PrivateFinalInner.class.getModifiers();
        if (!Modifier.isPrivate(mods) || !Modifier.isFinal(mods) || !Modifier.isStatic(mods)) {
            throw new AssertionError("PrivateFinalInner modifiers: " + mods);
        }
        System.out.println("JVMS.4.7.6.ENCLOSING passed");
    }
}
