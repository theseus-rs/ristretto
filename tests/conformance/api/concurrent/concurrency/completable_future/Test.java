import java.util.concurrent.CompletableFuture;
public class Test {
    public static void main(String[] args) throws Exception {
        CompletableFuture<Integer> a = CompletableFuture.supplyAsync(() -> 20).thenApply(x -> x + 2);
        CompletableFuture<Integer> b0 = CompletableFuture.supplyAsync(() -> {
            if (true) throw new RuntimeException("err");
            return 0;
        });
        CompletableFuture<Integer> b = b0.exceptionally(ex -> 20).thenCompose(x -> CompletableFuture.completedFuture(x));
        int combined = a.thenCombine(b, (x, y) -> x + y).get();
        if (combined != 42) throw new AssertionError("combined=" + combined);
        System.out.println("API.CONCURRENT.COMPLETABLE_FUTURE passed");
    }
}
