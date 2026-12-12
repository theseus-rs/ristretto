import java.io.ByteArrayOutputStream;
import support.ClassBuilder;

public class Test {
    static final class ByteLoader extends ClassLoader {
        private final java.util.Map<String, byte[]> classes = new java.util.HashMap<>();

        ByteLoader(ClassLoader parent) {
            super(parent);
        }

        void add(String name, byte[] bytes) {
            classes.put(name, bytes);
        }

        @Override
        protected Class<?> findClass(String name) throws ClassNotFoundException {
            byte[] bytes = classes.get(name);
            if (bytes == null) {
                throw new ClassNotFoundException(name);
            }
            return defineClass(name, bytes, 0, bytes.length);
        }
    }

    private static String loadAndInit(String name, byte[] bytes, ByteLoader extra) {
        try {
            ByteLoader loader = (extra != null) ? extra : new ByteLoader(Test.class.getClassLoader());
            loader.add(name, bytes);
            Class.forName(name, true, loader);
            return "OK";
        } catch (Throwable t) {
            return t.getClass().getName();
        }
    }

    public static void main(String[] args) {
        // 1. Missing target class during assignability check -> NoClassDefFoundError
        byte[] missingTarget = ClassBuilder.of("VerifyMissingTarget")
                .version(52, 0)
                .withDefaultConstructor()
                .withMethod(ClassBuilder.ACC_PUBLIC | ClassBuilder.ACC_STATIC,
                        "f", "(Ljava/lang/String;)LMissingVerifyTarget;", 1, 1, c -> c
                                .aload(0)
                                .areturn())
                .build();
        System.out.println("MISSING_TARGET:" + loadAndInit("VerifyMissingTarget", missingTarget, null));

        // 2. Missing source class during assignability check -> NoClassDefFoundError
        byte[] missingSource = ClassBuilder.of("VerifyMissingSource")
                .version(52, 0)
                .withDefaultConstructor()
                .withMethod(ClassBuilder.ACC_PUBLIC | ClassBuilder.ACC_STATIC,
                        "f", "(LMissingVerifySource;)Ljava/lang/String;", 1, 1, c -> c
                                .aload(0)
                                .areturn())
                .build();
        System.out.println("MISSING_SOURCE:" + loadAndInit("VerifyMissingSource", missingSource, null));

        // 3. Missing superclass of source class during assignability check -> NoClassDefFoundError
        byte[] subOfMissing = ClassBuilder.of("SubOfMissingBase")
                .version(52, 0)
                .superClass("MissingVerifyBase")
                .withDefaultConstructor()
                .build();
        byte[] missingSuper = ClassBuilder.of("VerifyMissingSuper")
                .version(52, 0)
                .withDefaultConstructor()
                .withMethod(ClassBuilder.ACC_PUBLIC | ClassBuilder.ACC_STATIC,
                        "f", "(LSubOfMissingBase;)Ljava/lang/Number;", 1, 1, c -> c
                                .aload(0)
                                .areturn())
                .build();
        ByteLoader superLoader = new ByteLoader(Test.class.getClassLoader());
        superLoader.add("SubOfMissingBase", subOfMissing);
        System.out.println("MISSING_SUPER:" + loadAndInit("VerifyMissingSuper", missingSuper, superLoader));

        // 4. Interface target with missing source class -> OK (JVMS 4.10.1.2 does not load source)
        byte[] ifaceTarget = ClassBuilder.of("VerifyInterfaceTarget")
                .version(52, 0)
                .withDefaultConstructor()
                .withMethod(ClassBuilder.ACC_PUBLIC | ClassBuilder.ACC_STATIC,
                        "f", "(LMissingVerifySource;)Ljava/lang/Runnable;", 1, 1, c -> c
                                .aload(0)
                                .areturn())
                .build();
        System.out.println("IFACE_TARGET_MISSING_SRC:" + loadAndInit("VerifyInterfaceTarget", ifaceTarget, null));

        // 5. Type mismatch between known classes -> VerifyError
        byte[] typeMismatch = ClassBuilder.of("VerifyTypeMismatch")
                .version(52, 0)
                .withDefaultConstructor()
                .withMethod(ClassBuilder.ACC_PUBLIC | ClassBuilder.ACC_STATIC,
                        "f", "(Ljava/lang/Integer;)Ljava/lang/String;", 1, 1, c -> c
                                .aload(0)
                                .areturn())
                .build();
        System.out.println("TYPE_MISMATCH:" + loadAndInit("VerifyTypeMismatch", typeMismatch, null));

        // 6. Malformed StackMapTable Object_variable_info pointing to Utf8 -> ClassFormatError
        ClassBuilder badSmtCpBuilder = ClassBuilder.of("VerifyBadSmtCpTag")
                .version(52, 0)
                .withDefaultConstructor();
        int badUtf8Idx = badSmtCpBuilder.cp().utf8("notAClassEntry");
        badSmtCpBuilder.withMethod(ClassBuilder.ACC_PUBLIC | ClassBuilder.ACC_STATIC,
                "f", "()V", 1, 1, c -> {
                    support.CodeBuilder.Label target = c.newLabel();
                    c.gotoLabel(target);
                    c.label(target);
                    c.returnVoid();
                    ByteArrayOutputStream smt = new ByteArrayOutputStream();
                    ClassBuilder.writeU2(smt, 1); // number_of_entries = 1
                    smt.write(255); // full_frame
                    ClassBuilder.writeU2(smt, 3); // offset_delta = 3 (pc of return)
                    ClassBuilder.writeU2(smt, 1); // 1 local
                    smt.write(7); // ITEM_Object
                    ClassBuilder.writeU2(smt, badUtf8Idx); // wrong CP tag (Utf8, not Class)
                    ClassBuilder.writeU2(smt, 0); // 0 stack items
                    c.withCodeAttribute("StackMapTable", smt.toByteArray());
                });
        System.out.println("BAD_SMT_CP_TAG:" + loadAndInit("VerifyBadSmtCpTag", badSmtCpBuilder.build(), null));

        // 7. Malformed StackMapTable chop_frame chopping more locals than exist -> ClassFormatError
        ClassBuilder badSmtChopBuilder = ClassBuilder.of("VerifyBadSmtChop")
                .version(52, 0)
                .withDefaultConstructor();
        badSmtChopBuilder.withMethod(ClassBuilder.ACC_PUBLIC | ClassBuilder.ACC_STATIC,
                "f", "(I)V", 1, 1, c -> {
                    support.CodeBuilder.Label target = c.newLabel();
                    c.gotoLabel(target);
                    c.label(target);
                    c.returnVoid();
                    ByteArrayOutputStream smt = new ByteArrayOutputStream();
                    ClassBuilder.writeU2(smt, 1); // number_of_entries = 1
                    smt.write(248); // chop_frame (chop 3 locals, only 1 exists)
                    ClassBuilder.writeU2(smt, 3); // offset_delta = 3
                    c.withCodeAttribute("StackMapTable", smt.toByteArray());
                });
        System.out.println("BAD_SMT_CHOP:" + loadAndInit("VerifyBadSmtChop", badSmtChopBuilder.build(), null));

        // 8. Bytecode getstatic pointing to Utf8 instead of Fieldref -> VerifyError
        ClassBuilder badGetstaticBuilder = ClassBuilder.of("VerifyBadGetstaticCp")
                .version(52, 0)
                .withDefaultConstructor();
        int utf8CpIdx = badGetstaticBuilder.cp().utf8("notAFieldref");
        badGetstaticBuilder.withMethod(ClassBuilder.ACC_PUBLIC | ClassBuilder.ACC_STATIC,
                "f", "()V", 1, 0, c -> c
                        .u1(0xB2).u2(utf8CpIdx) // getstatic #utf8
                        .pop()
                        .returnVoid());
        System.out.println("BAD_GETSTATIC_CP:" + loadAndInit("VerifyBadGetstaticCp", badGetstaticBuilder.build(), null));
    }
}
