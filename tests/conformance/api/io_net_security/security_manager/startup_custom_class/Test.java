public class Test {
    @SuppressWarnings("removal")
    public static void main(String[] args) {
        SecurityManager sm = System.getSecurityManager();
        System.out.println("sm.present=" + (sm != null));
        System.out.println("sm.class=" + (sm != null ? sm.getClass().getName() : "null"));

        System.out.println("allowed=" + (System.getProperty("java.version") != null));
        try {
            System.getProperty("custom.startup.blocked");
            System.out.println("blocked=UNEXPECTED_OK");
        } catch (SecurityException e) {
            System.out.println("blocked=" + e.getMessage());
        }
    }
}
