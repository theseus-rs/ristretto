import java.util.HashMap;
import java.util.Map;
import support.ClassBuilder;

public class Test {
    static final class MapLoader extends ClassLoader {
        private final Map<String, byte[]> own = new HashMap<>();
        private final Map<String, ClassLoader> delegates = new HashMap<>();

        MapLoader(ClassLoader parent) {
            super(parent);
        }

        MapLoader with(String name, byte[] bytes) {
            own.put(name, bytes);
            return this;
        }

        MapLoader delegate(String name, ClassLoader target) {
            delegates.put(name, target);
            return this;
        }

        @Override
        protected Class<?> loadClass(String name, boolean resolve) throws ClassNotFoundException {
            ClassLoader target = delegates.get(name);
            if (target != null) {
                return target.loadClass(name);
            }
            byte[] bytes = own.get(name);
            if (bytes != null) {
                Class<?> c = findLoadedClass(name);
                if (c == null) {
                    c = defineClass(name, bytes, 0, bytes.length);
                }
                if (resolve) {
                    resolveClass(c);
                }
                return c;
            }
            return super.loadClass(name, resolve);
        }
    }

    private static String classify(Throwable t) {
        if (t instanceof java.lang.reflect.InvocationTargetException && t.getCause() != null) {
            t = t.getCause();
        }
        return (t instanceof LinkageError) ? "LinkageError" : t.getClass().getName();
    }

    public static void main(String[] args) throws Exception {
        byte[] tokenBytes = ClassBuilder.of("Token")
                .version(52, 0)
                .withDefaultConstructor()
                .build();

        // 1. invokevirtual parameter type loader constraint
        byte[] baseParamBytes = ClassBuilder.of("BaseParam")
                .version(52, 0)
                .withDefaultConstructor()
                .withMethod(ClassBuilder.ACC_PUBLIC, "accept", "(LToken;)V", 1, 2, c -> c.returnVoid())
                .build();
        byte[] subParamBytes = ClassBuilder.of("SubParam")
                .version(52, 0)
                .superClass("BaseParam")
                .withMethod(ClassBuilder.ACC_PUBLIC, "<init>", "()V", 1, 1, c -> c
                        .aload(0).invokespecial("BaseParam", "<init>", "()V").returnVoid())
                .withMethod(ClassBuilder.ACC_PUBLIC, "accept", "(LToken;)V", 1, 2, c -> c.returnVoid())
                .build();
        byte[] virtualCallerBytes = ClassBuilder.of("VirtualCaller")
                .version(52, 0)
                .withDefaultConstructor()
                .withMethod(ClassBuilder.ACC_PUBLIC | ClassBuilder.ACC_STATIC, "call", "(LBaseParam;)V", 2, 1, c -> c
                        .aload(0)
                        .aconstNull()
                        .invokevirtual("BaseParam", "accept", "(LToken;)V")
                        .returnVoid())
                .build();

        MapLoader vParent = new MapLoader(Test.class.getClassLoader())
                .with("Token", tokenBytes)
                .with("BaseParam", baseParamBytes)
                .with("VirtualCaller", virtualCallerBytes);
        MapLoader vConflict = new MapLoader(vParent)
                .with("Token", tokenBytes)
                .with("SubParam", subParamBytes);
        MapLoader vCompat = new MapLoader(vParent)
                .with("SubParam", subParamBytes);

        vParent.loadClass("Token");
        vConflict.loadClass("Token");

        try {
            Class<?> baseCls = vParent.loadClass("BaseParam");
            Class<?> subCls = vConflict.loadClass("SubParam");
            Object sub = subCls.getDeclaredConstructor().newInstance();
            vParent.loadClass("VirtualCaller").getMethod("call", baseCls).invoke(null, sub);
            System.out.println("VIRTUAL_CONFLICT:OK");
        } catch (Throwable t) {
            System.out.println("VIRTUAL_CONFLICT:" + classify(t));
        }

        try {
            Class<?> baseCls = vParent.loadClass("BaseParam");
            Class<?> subCls = vCompat.loadClass("SubParam");
            Object sub = subCls.getDeclaredConstructor().newInstance();
            vParent.loadClass("VirtualCaller").getMethod("call", baseCls).invoke(null, sub);
            System.out.println("VIRTUAL_COMPAT:OK");
        } catch (Throwable t) {
            System.out.println("VIRTUAL_COMPAT:" + classify(t));
        }

        // 2. invokeinterface direct implementation loader constraint
        byte[] ifaceBytes = ClassBuilder.of("TokenProducer")
                .version(52, 0)
                .access(ClassBuilder.ACC_PUBLIC | ClassBuilder.ACC_INTERFACE | ClassBuilder.ACC_ABSTRACT)
                .withAbstractMethod(ClassBuilder.ACC_PUBLIC | ClassBuilder.ACC_ABSTRACT, "produce", "()LToken;")
                .build();
        byte[] implBytes = ClassBuilder.of("ImplProducer")
                .version(52, 0)
                .addInterface("TokenProducer")
                .withDefaultConstructor()
                .withMethod(ClassBuilder.ACC_PUBLIC, "produce", "()LToken;", 1, 1, c -> c
                        .aconstNull().areturn())
                .build();
        byte[] ifaceCallerBytes = ClassBuilder.of("InterfaceCaller")
                .version(52, 0)
                .withDefaultConstructor()
                .withMethod(ClassBuilder.ACC_PUBLIC | ClassBuilder.ACC_STATIC, "call", "(LTokenProducer;)Ljava/lang/Object;", 1, 1, c -> c
                        .aload(0)
                        .invokeinterface("TokenProducer", "produce", "()LToken;", 1)
                        .areturn())
                .build();

        MapLoader iParent = new MapLoader(Test.class.getClassLoader())
                .with("Token", tokenBytes)
                .with("TokenProducer", ifaceBytes)
                .with("InterfaceCaller", ifaceCallerBytes);
        MapLoader iConflict = new MapLoader(iParent)
                .with("Token", tokenBytes)
                .with("ImplProducer", implBytes);
        MapLoader iCompat = new MapLoader(iParent)
                .with("ImplProducer", implBytes);

        iParent.loadClass("Token");
        iConflict.loadClass("Token");

        try {
            Class<?> ifaceCls = iParent.loadClass("TokenProducer");
            Class<?> implCls = iConflict.loadClass("ImplProducer");
            Object impl = implCls.getDeclaredConstructor().newInstance();
            iParent.loadClass("InterfaceCaller").getMethod("call", ifaceCls).invoke(null, impl);
            System.out.println("INTERFACE_CONFLICT:OK");
        } catch (Throwable t) {
            System.out.println("INTERFACE_CONFLICT:" + classify(t));
        }

        try {
            Class<?> ifaceCls = iParent.loadClass("TokenProducer");
            Class<?> implCls = iCompat.loadClass("ImplProducer");
            Object impl = implCls.getDeclaredConstructor().newInstance();
            iParent.loadClass("InterfaceCaller").getMethod("call", ifaceCls).invoke(null, impl);
            System.out.println("INTERFACE_COMPAT:OK");
        } catch (Throwable t) {
            System.out.println("INTERFACE_COMPAT:" + classify(t));
        }

        // 3. invokeinterface via inherited superclass implementation (JVMS 5.4.2 clause 2 & 5.4.6)
        byte[] superImplBytes = ClassBuilder.of("SuperProducer")
                .version(52, 0)
                .withDefaultConstructor()
                .withMethod(ClassBuilder.ACC_PUBLIC, "produce", "()LToken;", 1, 1, c -> c
                        .aconstNull().areturn())
                .build();
        byte[] bridgeSubBytes = ClassBuilder.of("BridgeProducer")
                .version(52, 0)
                .superClass("SuperProducer")
                .addInterface("TokenProducer")
                .withMethod(ClassBuilder.ACC_PUBLIC, "<init>", "()V", 1, 1, c -> c
                        .aload(0).invokespecial("SuperProducer", "<init>", "()V").returnVoid())
                .build();

        MapLoader loaderA = new MapLoader(Test.class.getClassLoader())
                .with("Token", tokenBytes)
                .with("SuperProducer", superImplBytes);
        MapLoader loaderB = new MapLoader(Test.class.getClassLoader())
                .with("Token", tokenBytes)
                .with("TokenProducer", ifaceBytes)
                .with("InterfaceCaller", ifaceCallerBytes);
        MapLoader loaderC = new MapLoader(Test.class.getClassLoader())
                .delegate("SuperProducer", loaderA)
                .delegate("TokenProducer", loaderB)
                .with("BridgeProducer", bridgeSubBytes);

        loaderA.loadClass("Token");
        loaderB.loadClass("Token");

        try {
            Class<?> ifaceCls = loaderB.loadClass("TokenProducer");
            Class<?> bridgeCls = loaderC.loadClass("BridgeProducer");
            Object bridge = bridgeCls.getDeclaredConstructor().newInstance();
            loaderB.loadClass("InterfaceCaller").getMethod("call", ifaceCls).invoke(null, bridge);
            System.out.println("INHERITED_INTERFACE_CONFLICT:OK");
        } catch (Throwable t) {
            System.out.println("INHERITED_INTERFACE_CONFLICT:" + classify(t));
        }
    }
}
