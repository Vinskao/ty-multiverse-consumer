// Intentionally empty. main holds only the Rust consumer, which GitHub Actions builds (.github/workflows/rust-image.yml)
// and which is deployed by hand (k8s/deployment.yaml). The Java consumer and its Jenkins pipeline are on branch java-legacy.
pipeline {
    agent none
    stages {
        stage('Nothing to build') {
            steps { echo 'Consumer is built by GitHub Actions; see docs/RUST_MIGRATION_PLAN.md.' }
        }
    }
}
