# Start with a base image that has Java (using Eclipse Temurin for JDK 21)
# This base includes Ubuntu's patched apt and libapt-pkg7.0 for CVE-2026-109518.
FROM eclipse-temurin:21-jre@sha256:d77e090ae1f6970c047b443c6f0a6c1358b0426d44432bb5a7753408cd43de0d

# Set the working directory
WORKDIR /app

# Copy the application's JAR and dependencies
COPY target/ty-multiverse-consumer.jar /app/ty-multiverse-consumer.jar

# Set the working directory
WORKDIR /app

# Expose the application's port
EXPOSE 8081

# Set the environment variable for Spring profile
ENV SPRING_PROFILES_ACTIVE=platform

# Set JVM memory options
ENV JAVA_OPTS="-Xms512m -Xmx1g -XX:+UseG1GC -XX:MaxGCPauseMillis=200 -XX:+UseStringDeduplication"

# Run as the base image's non-root user (uid 1000); k8s also enforces runAsNonRoot
USER 1000:1000

# Run the application with the specified profile and JVM options
ENTRYPOINT ["sh", "-c", "java $JAVA_OPTS -jar /app/ty-multiverse-consumer.jar --spring.profiles.active=${SPRING_PROFILES_ACTIVE}"]
