// Remoru の Android アプリ（ホストの Web を WebView で開く殻）。設計：docs/design/03_architecture.md「Android アプリ（APK）」
pluginManagement {
    repositories {
        google()
        mavenCentral()
        gradlePluginPortal()
    }
}
dependencyResolutionManagement {
    repositoriesMode.set(RepositoriesMode.FAIL_ON_PROJECT_REPOS)
    repositories {
        google()
        mavenCentral()
    }
}
rootProject.name = "remoru-android"
include(":app")
