// buildSrc is a build of its own, so its plugin classpath (kotlin-dsl and
// Kotlin's artifacts) would come from the Gradle Plugin Portal alone, which
// redirects to Maven Central and sometimes answers "not found" on CI runners.
// Ask Maven Central and Google first, the portal only for what it alone hosts.
pluginManagement {
    repositories {
        mavenCentral()
        google()
        gradlePluginPortal()
    }
}
