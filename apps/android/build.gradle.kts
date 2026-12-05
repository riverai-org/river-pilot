plugins {
    alias(libs.plugins.android.application) apply false
    alias(libs.plugins.kotlin.jvm) apply false
    alias(libs.plugins.kotlin.compose) apply false
    alias(libs.plugins.kotlin.serialization) apply false
}

val formatter by configurations.creating {
    isCanBeConsumed = false
    attributes.attribute(Bundling.BUNDLING_ATTRIBUTE, objects.named(Bundling.SHADOWED))
}

dependencies {
    formatter(libs.ktfmt)
}

tasks.register<JavaExec>("checkKotlinFormat") {
    group = "verification"
    description = "Report Kotlin files that differ from the Kotlin-style formatter."
    classpath = formatter
    mainClass.set("com.facebook.ktfmt.cli.Main")
    val sources = fileTree(rootDir) {
        include("app/src/**/*.kt", "kit/src/**/*.kt")
        if (!providers.gradleProperty("formatAll").isPresent) {
            exclude(rootProject.file("gradle/ktfmt-baseline.txt").readLines())
        }
    }
    args("--kotlinlang-style", "--dry-run", "--set-exit-if-changed")
    args(sources.files.sorted())
    onlyIf { !sources.isEmpty }
}
