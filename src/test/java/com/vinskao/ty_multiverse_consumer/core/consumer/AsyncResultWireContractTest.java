package com.vinskao.ty_multiverse_consumer.core.consumer;

import com.fasterxml.jackson.databind.JsonNode;
import com.fasterxml.jackson.databind.ObjectMapper;
import com.vinskao.ty_multiverse_consumer.core.dto.AsyncMessageDTO;
import com.vinskao.ty_multiverse_consumer.core.dto.AsyncResultMessage;
import org.junit.jupiter.params.ParameterizedTest;
import org.junit.jupiter.params.provider.ValueSource;
import org.springframework.http.converter.json.Jackson2ObjectMapperBuilder;

import java.nio.file.Path;

import static org.assertj.core.api.Assertions.assertThat;

class AsyncResultWireContractTest {
    private final ObjectMapper mapper = Jackson2ObjectMapperBuilder.json().build();

    @ParameterizedTest
    @ValueSource(strings = {
            "people-get-names", "weapon-get-all", "people-get-all",
            "people-get-by-name", "weapon-get-by-name",
            "people-batch-damage", "weapon-get-by-owner", "weapon-exists"
    })
    void requestAndReplyMatchProductionEnvelope(String queue) throws Exception {
        JsonNode fixture = mapper.readTree(
                Path.of("tests", "fixtures", queue, "production-shape.json").toFile());
        AsyncMessageDTO request = mapper.treeToValue(fixture.get("request"), AsyncMessageDTO.class);
        JsonNode serializedRequest = mapper.valueToTree(request);
        assertThat(serializedRequest).isEqualTo(fixture.get("request"));
        JsonNode reply = fixture.get("reply");
        AsyncResultMessage result = switch (reply.get("status").asText()) {
            case "completed" -> AsyncResultMessage.completed(request.getRequestId(), reply.get("data"));
            case "failed" -> AsyncResultMessage.failed(request.getRequestId(), reply.get("error").asText());
            default -> throw new IllegalArgumentException("Unexpected fixture status");
        };
        result.setTimestamp(reply.get("timestamp").asText());

        JsonNode serialized = mapper.valueToTree(result);
        assertThat(serialized).isEqualTo(reply);
    }
}
