# {{project_name}}

Spring Boot {{boot_version}} on Java {{java_version}}, built with {{#if build_tool == "maven"}}Maven{{else}}Gradle{{/if}}.

{{#if build_tool == "maven"}}
```sh
mvn spring-boot:run      # start on http://localhost:8080/hello?name=you
mvn test                 # tests
mvn package              # executable jar in target/
```

Run `mvn -N wrapper:wrapper` once to add `./mvnw` so others don't need Maven installed.
{{else}}
```sh
gradle bootRun           # start on http://localhost:8080/hello?name=you
gradle test              # tests
gradle bootJar           # executable jar in build/libs/
```

Run `gradle wrapper` once to add `./gradlew` so others don't need Gradle installed.
{{/if}}
