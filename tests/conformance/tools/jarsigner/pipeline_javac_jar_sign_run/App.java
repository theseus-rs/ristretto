public class App {
    public static void main(String[] args) {
        int sum = 0;
        for (int i = 1; i <= 9; i++) {
            sum += i;
        }
        System.out.println("PIPELINE_SIGNED_APP_OK:" + (sum - 3));
    }
}
