public class UnreachableCode {
    int broken(boolean b) {
        if (b) {
            return 1;
            int dead = 2;
        }
    }
}
