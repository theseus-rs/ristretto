package org.theseus.ristretto.springboot.client;

import java.io.IOException;
import java.net.URI;
import java.net.http.HttpClient;
import java.net.http.HttpRequest;
import java.net.http.HttpResponse;
import java.time.Duration;
import java.util.regex.Matcher;
import java.util.regex.Pattern;

public final class ShowcaseClient {
    private static final Pattern ID_PATTERN = Pattern.compile("\"id\"\\s*:\\s*(\\d+)");

    private ShowcaseClient() {}

    public static void main(String[] args) throws IOException, InterruptedException {
        if (args.length < 1) {
            System.err.println("Usage: ShowcaseClient <base-url>");
            throw new IllegalArgumentException("Missing base URL argument");
        }
        String baseUrl = args[0].endsWith("/") ? args[0].substring(0, args[0].length() - 1) : args[0];

        try (HttpClient http =
                HttpClient.newBuilder()
                        .version(HttpClient.Version.HTTP_1_1)
                        .connectTimeout(Duration.ofSeconds(10))
                        .build()) {
            System.out.println("Connecting to REST API at " + baseUrl);

            // 1. List initial empty table
            HttpResponse<String> initialList = send(http, "GET", baseUrl, null);
            requireStatus(initialList, 200);
            requireContains(initialList.body(), "[]");

            // 2. Create first task
            String firstPayload =
                    "{\"title\":\"Run Spring Boot 4 on Ristretto\",\"completed\":false}";
            HttpResponse<String> createdFirst = send(http, "POST", baseUrl, firstPayload);
            requireStatus(createdFirst, 201);
            long firstId = extractId(createdFirst.body());

            // 3. Create second task
            String secondPayload =
                    "{\"title\":\"Store data in PostgreSQL 19.0.0\",\"completed\":false}";
            HttpResponse<String> createdSecond = send(http, "POST", baseUrl, secondPayload);
            requireStatus(createdSecond, 201);
            long secondId = extractId(createdSecond.body());

            // 4. List all tasks
            HttpResponse<String> allTasks = send(http, "GET", baseUrl, null);
            requireStatus(allTasks, 200);
            requireContains(allTasks.body(), "Run Spring Boot 4 on Ristretto");
            requireContains(allTasks.body(), "Store data in PostgreSQL 19.0.0");

            // 5. Fetch single task by id
            HttpResponse<String> fetchedFirst = send(http, "GET", baseUrl + "/" + firstId, null);
            requireStatus(fetchedFirst, 200);
            requireContains(fetchedFirst.body(), "Run Spring Boot 4 on Ristretto");
            requireContains(fetchedFirst.body(), "\"completed\":false");

            // 6. Update first task
            String updatePayload =
                    "{\"title\":\"Run Spring Boot 4 on Ristretto (done)\",\"completed\":true}";
            HttpResponse<String> updatedFirst =
                    send(http, "PUT", baseUrl + "/" + firstId, updatePayload);
            requireStatus(updatedFirst, 200);
            requireContains(updatedFirst.body(), "Run Spring Boot 4 on Ristretto (done)");
            requireContains(updatedFirst.body(), "\"completed\":true");

            // 7. Delete second task
            HttpResponse<String> deletedSecond =
                    send(http, "DELETE", baseUrl + "/" + secondId, null);
            requireStatus(deletedSecond, 204);

            // 8. Confirm deleted task returns 404
            HttpResponse<String> missingSecond = send(http, "GET", baseUrl + "/" + secondId, null);
            requireStatus(missingSecond, 404);

            // 9. Verify final database state
            HttpResponse<String> finalList = send(http, "GET", baseUrl, null);
            requireStatus(finalList, 200);
            requireContains(finalList.body(), "Run Spring Boot 4 on Ristretto (done)");
            if (finalList.body().contains("Store data in PostgreSQL 19.0.0")) {
                fail("Deleted task still present in list: " + finalList.body());
            }

            System.out.println("CRUD verification succeeded for all operations.");
        }
    }

    private static HttpResponse<String> send(
            HttpClient http, String method, String url, String jsonBody)
            throws IOException, InterruptedException {
        HttpRequest.Builder builder =
                HttpRequest.newBuilder()
                        .uri(URI.create(url))
                        .timeout(Duration.ofSeconds(15))
                        .header("Accept", "application/json");
        if (jsonBody != null) {
            builder.header("Content-Type", "application/json");
            builder.method(method, HttpRequest.BodyPublishers.ofString(jsonBody));
            System.out.println("--> " + method + " " + url + " " + jsonBody);
        } else {
            builder.method(method, HttpRequest.BodyPublishers.noBody());
            System.out.println("--> " + method + " " + url);
        }

        HttpResponse<String> response = http.send(builder.build(), HttpResponse.BodyHandlers.ofString());
        String body = response.body();
        if (body == null || body.isEmpty()) {
            System.out.println("<-- " + response.statusCode());
        } else {
            System.out.println("<-- " + response.statusCode() + " " + body);
        }
        return response;
    }

    private static long extractId(String body) {
        Matcher matcher = ID_PATTERN.matcher(body);
        if (!matcher.find()) {
            fail("Could not find task id in JSON body: " + body);
        }
        return Long.parseLong(matcher.group(1));
    }

    private static void requireStatus(HttpResponse<String> response, int expected) {
        if (response.statusCode() != expected) {
            fail(
                    "Expected HTTP "
                            + expected
                            + " but received "
                            + response.statusCode()
                            + " (body: "
                            + response.body()
                            + ")");
        }
    }

    private static void requireContains(String body, String needle) {
        if (body == null || !body.contains(needle)) {
            fail("Expected response body to contain '" + needle + "' but got: " + body);
        }
    }

    private static void fail(String message) {
        System.err.println("Verification error: " + message);
        throw new IllegalStateException(message);
    }
}
