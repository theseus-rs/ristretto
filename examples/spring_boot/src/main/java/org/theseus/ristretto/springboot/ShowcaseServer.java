package org.theseus.ristretto.springboot;

import java.io.IOException;
import java.net.URI;
import java.util.Optional;
import java.util.concurrent.atomic.AtomicReference;
import jakarta.servlet.ServletException;
import org.slf4j.Logger;
import org.slf4j.LoggerFactory;
import org.springframework.boot.SpringApplication;
import org.springframework.boot.autoconfigure.SpringBootApplication;
import org.springframework.boot.context.event.ApplicationReadyEvent;
import org.springframework.context.ConfigurableApplicationContext;
import org.springframework.context.annotation.Bean;
import org.springframework.context.event.EventListener;
import org.springframework.web.servlet.function.RouterFunction;
import org.springframework.web.servlet.function.RouterFunctions;
import org.springframework.web.servlet.function.ServerRequest;
import org.springframework.web.servlet.function.ServerResponse;

@SpringBootApplication
public class ShowcaseServer {
    private static final Logger LOG = LoggerFactory.getLogger(ShowcaseServer.class);
    private static final AtomicReference<ConfigurableApplicationContext> CONTEXT =
            new AtomicReference<>();

    private final TaskStorage storage;

    public ShowcaseServer(TaskStorage storage) {
        this.storage = storage;
    }

    public static void main(String[] args) {
        ConfigurableApplicationContext context = SpringApplication.run(ShowcaseServer.class, args);
        CONTEXT.set(context);
    }

    public static void shutdown() {
        ConfigurableApplicationContext context = CONTEXT.getAndSet(null);
        if (context != null && context.isActive()) {
            LOG.info("Closing Spring Boot application context");
            SpringApplication.exit(context, () -> 0);
        }
    }

    @EventListener(ApplicationReadyEvent.class)
    public void onReady() {
        LOG.info("PostgreSQL ready: {}", storage.postgresVersion());
    }

    @Bean
    public RouterFunction<ServerResponse> taskRoutes(TaskStorage taskStorage) {
        return RouterFunctions.route()
                .GET("/api/tasks", request -> handleList(taskStorage))
                .GET("/api/tasks/{id}", request -> handleGet(taskStorage, request))
                .POST("/api/tasks", request -> handleCreate(taskStorage, request))
                .PUT("/api/tasks/{id}", request -> handleUpdate(taskStorage, request))
                .DELETE("/api/tasks/{id}", request -> handleDelete(taskStorage, request))
                .build();
    }

    private static ServerResponse handleList(TaskStorage taskStorage) {
        var tasks = taskStorage.listAll();
        LOG.info("GET /api/tasks -> {} item(s)", tasks.size());
        return ServerResponse.ok().body(tasks);
    }

    private static ServerResponse handleGet(TaskStorage taskStorage, ServerRequest request) {
        Optional<Long> parsedId = parseId(request);
        if (parsedId.isEmpty()) {
            return ServerResponse.badRequest().build();
        }
        long id = parsedId.get();
        return taskStorage
                .fetchOne(id)
                .map(task -> {
                    LOG.info("GET /api/tasks/{} -> 200", id);
                    return ServerResponse.ok().body(task);
                })
                .orElseGet(() -> {
                    LOG.info("GET /api/tasks/{} -> 404", id);
                    return ServerResponse.notFound().build();
                });
    }

    private static ServerResponse handleCreate(TaskStorage taskStorage, ServerRequest request)
            throws ServletException, IOException {
        TaskRecord.Input input = request.body(TaskRecord.Input.class);
        if (input == null || input.title() == null || input.title().isBlank()) {
            return ServerResponse.badRequest().build();
        }
        TaskRecord created = taskStorage.insert(input.title().trim(), input.completed());
        LOG.info("POST /api/tasks -> 201 (id={})", created.id());
        return ServerResponse.created(URI.create("/api/tasks/" + created.id())).body(created);
    }

    private static ServerResponse handleUpdate(TaskStorage taskStorage, ServerRequest request)
            throws ServletException, IOException {
        Optional<Long> parsedId = parseId(request);
        if (parsedId.isEmpty()) {
            return ServerResponse.badRequest().build();
        }
        TaskRecord.Input input = request.body(TaskRecord.Input.class);
        if (input == null || input.title() == null || input.title().isBlank()) {
            return ServerResponse.badRequest().build();
        }
        long id = parsedId.get();
        return taskStorage
                .replace(id, input.title().trim(), input.completed())
                .map(updated -> {
                    LOG.info("PUT /api/tasks/{} -> 200", id);
                    return ServerResponse.ok().body(updated);
                })
                .orElseGet(() -> {
                    LOG.info("PUT /api/tasks/{} -> 404", id);
                    return ServerResponse.notFound().build();
                });
    }

    private static ServerResponse handleDelete(TaskStorage taskStorage, ServerRequest request) {
        Optional<Long> parsedId = parseId(request);
        if (parsedId.isEmpty()) {
            return ServerResponse.badRequest().build();
        }
        long id = parsedId.get();
        if (taskStorage.remove(id)) {
            LOG.info("DELETE /api/tasks/{} -> 204", id);
            return ServerResponse.noContent().build();
        }
        LOG.info("DELETE /api/tasks/{} -> 404", id);
        return ServerResponse.notFound().build();
    }

    private static Optional<Long> parseId(ServerRequest request) {
        try {
            return Optional.of(Long.parseLong(request.pathVariable("id")));
        } catch (NumberFormatException ignored) {
            return Optional.empty();
        }
    }
}
