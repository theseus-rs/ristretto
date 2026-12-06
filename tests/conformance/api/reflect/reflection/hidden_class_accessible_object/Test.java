import java.lang.invoke.MethodHandles;
import java.lang.reflect.Field;
import java.lang.reflect.Method;
import support.ClassBuilder;
import support.CodeBuilder;

public class Test {
    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("HiddenReflectSample")
                .majorVersion(55)
                .withDefaultConstructor()
                .withField(ClassBuilder.ACC_PRIVATE, "secret", "I")
                .withMethod(ClassBuilder.ACC_PRIVATE, "compute", "(I)I", 3, 2, c -> c
                        .aload(0)
                        .getfield("HiddenReflectSample", "secret", "I")
                        .iload(1)
                        .iadd()
                        .ireturn());

        MethodHandles.Lookup hiddenLookup = MethodHandles.lookup().defineHiddenClass(
                cb.build(), true, MethodHandles.Lookup.ClassOption.NESTMATE);
        Class<?> hidden = hiddenLookup.lookupClass();
        System.out.println("IS_HIDDEN:" + hidden.isHidden());

        Object inst = hidden.getDeclaredConstructor().newInstance();
        Field f = hidden.getDeclaredField("secret");
        f.setAccessible(true);
        f.setInt(inst, 35);
        System.out.println("FIELD:" + f.getInt(inst));

        Method m = hidden.getDeclaredMethod("compute", int.class);
        m.setAccessible(true);
        System.out.println("METHOD:" + m.invoke(inst, 7));
    }
}
