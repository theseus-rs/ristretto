public class Main {
    public static void main(String[] args) {
        System.out.println("prop=" + System.getProperty("ristretto.demo"));
        System.out.println("argc=" + args.length);
        for (int i = 0; i < args.length; i++) {
            System.out.println("arg[" + i + "]=" + args[i]);
        }
    }
}
