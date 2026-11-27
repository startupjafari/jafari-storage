plugins {
    kotlin("jvm") version "2.1.21"
    `java-library`
}

group = "dev.jafari"
version = "0.1.0"

repositories { mavenCentral() }

dependencies {
    // BLAKE3 (chunk addressing); everything else is the JDK.
    implementation("org.bouncycastle:bcprov-jdk18on:1.80")
    implementation("org.json:json:20250107")
    testImplementation(kotlin("test"))
}

kotlin { jvmToolchain(21) }

tasks.test {
    useJUnitPlatform()
    environment("JAFARI_VECTORS", file("../cdc-vectors.json").absolutePath)
    listOf("JAFARI_ENDPOINT", "JAFARI_ACCESS_KEY", "JAFARI_SECRET_KEY").forEach { name ->
        System.getenv(name)?.let { environment(name, it) }
    }
    testLogging { events("passed", "failed", "skipped"); showStandardStreams = false }
}
