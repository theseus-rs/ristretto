import support.ClassBuilder;
import support.MemoryLoader;

public class Test {
    public static void main(String[] args) throws Exception {
        // NestHost naming an array class descriptor (not a valid nest host class) must be rejected when resolving nest host.
        ClassBuilder cb = ClassBuilder.of("ArrayHostClaimant")
                .majorVersion(55)
                .withDefaultConstructor()
                .withNestHost("[Ljava/lang/String;");
        MemoryLoader loader = new MemoryLoader();
        try {
            Class<?> cls = loader.define("ArrayHostClaimant", cb.build());
            Class<?> host = cls.getNestHost();
            System.out.println("HOST_SELF:" + (host == cls));
        } catch (Throwable t) {
            System.out.println("DEFINE_OR_HOST:" + t.getClass().getName());
        }

        // NestMembers listing a nonexistent member fails getNestMembers with NoClassDefFoundError,
        // while getNestHost still returns self.
        ClassBuilder cb2 = ClassBuilder.of("MissingMemberHost")
                .majorVersion(55)
                .withDefaultConstructor()
                .withNestMembers("NoSuchNestedMember");
        Class<?> hostCls = loader.define("MissingMemberHost", cb2.build());
        System.out.println("HOST2_SELF:" + (hostCls.getNestHost() == hostCls));
        try {
            hostCls.getNestMembers();
            System.out.println("MEMBERS:UNEXPECTED_OK");
        } catch (Throwable t) {
            System.out.println("MEMBERS:" + t.getClass().getName());
        }
    }
}
