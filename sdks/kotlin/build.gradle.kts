import com.vanniktech.maven.publish.JavadocJar
import com.vanniktech.maven.publish.KotlinJvm
import com.vanniktech.maven.publish.SonatypeHost

plugins {
    kotlin("jvm") version "2.1.21"
    `java-library`
    // Maven Central (Central Portal) publishing, POM and signing.
    id("com.vanniktech.maven.publish") version "0.30.0"
}

// Coordinates (GROUP, POM_ARTIFACT_ID, VERSION_NAME) live in gradle.properties.
group = providers.gradleProperty("GROUP").get()
version = providers.gradleProperty("VERSION_NAME").get()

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

mavenPublishing {
    configure(KotlinJvm(javadocJar = JavadocJar.Empty(), sourcesJar = true))
    // Credentials come from ORG_GRADLE_PROJECT_mavenCentralUsername / …Password
    // (a Central Portal user token); nothing is published without them.
    publishToMavenCentral(SonatypeHost.CENTRAL_PORTAL, automaticRelease = true)
    // Signing needs ORG_GRADLE_PROJECT_signingInMemoryKey (ASCII-armoured
    // private key) and …KeyPassword; local publishToMavenLocal dry runs skip it.
    if (providers.gradleProperty("signingInMemoryKey").isPresent) {
        signAllPublications()
    }
    pom {
        name.set("Jafari Storage SDK for Kotlin")
        description.set("Jafari Storage SDK for Kotlin/JVM: JTP delta transfer, resumable uploads, media manifests, adaptive delivery, search and health passports")
        inceptionYear.set("2026")
        url.set("https://github.com/startupjafari/jafari-storage/tree/main/sdks/kotlin")
        licenses {
            license {
                name.set("Apache-2.0")
                url.set("https://www.apache.org/licenses/LICENSE-2.0.txt")
                distribution.set("repo")
            }
        }
        developers {
            developer {
                id.set("startupjafari")
                name.set("Mehman Jafari")
                url.set("https://github.com/startupjafari")
            }
        }
        scm {
            url.set("https://github.com/startupjafari/jafari-storage")
            connection.set("scm:git:https://github.com/startupjafari/jafari-storage.git")
            developerConnection.set("scm:git:ssh://git@github.com/startupjafari/jafari-storage.git")
        }
    }
}
