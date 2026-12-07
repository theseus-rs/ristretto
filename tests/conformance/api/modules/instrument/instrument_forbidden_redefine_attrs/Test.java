import java.lang.instrument.ClassDefinition;
import java.lang.instrument.Instrumentation;
import support.ClassBuilder;
import support.MemoryLoader;

public class Test {
    private static Instrumentation INST;

    public static void premain(String args, Instrumentation inst) {
        INST = inst;
    }

    public static void main(String[] args) throws Exception {
        // Attempt to redefine a class by adding a NestMembers attribute (prohibited by JVMS/Instrumentation spec).
        byte[] orig = ClassBuilder.of("RedefNestTarget")
                .majorVersion(61)
                .withDefaultConstructor()
                .build();
        byte[] changed = ClassBuilder.of("RedefNestTarget")
                .majorVersion(61)
                .withDefaultConstructor()
                .withNestMembers("RedefNestTarget$Child")
                .build();

        MemoryLoader loader = new MemoryLoader();
        Class<?> cls = loader.define("RedefNestTarget", orig);
        try {
            INST.redefineClasses(new ClassDefinition(cls, changed));
            System.out.println("NEST_REDEF:UNEXPECTED_OK");
        } catch (UnsupportedOperationException e) {
            System.out.println("NEST_REDEF:UnsupportedOperationException");
        }

        // Attempt to redefine a class by adding a PermittedSubclasses attribute (prohibited).
        byte[] origSeal = ClassBuilder.of("RedefSealTarget")
                .majorVersion(61)
                .withDefaultConstructor()
                .build();
        byte[] changedSeal = ClassBuilder.of("RedefSealTarget")
                .majorVersion(61)
                .withDefaultConstructor()
                .withPermittedSubclasses("RedefSealSub")
                .build();
        Class<?> sealCls = loader.define("RedefSealTarget", origSeal);
        try {
            INST.redefineClasses(new ClassDefinition(sealCls, changedSeal));
            System.out.println("SEAL_REDEF:UNEXPECTED_OK");
        } catch (UnsupportedOperationException e) {
            System.out.println("SEAL_REDEF:UnsupportedOperationException");
        }
    }
}
