pipeline {
    agent {
        kubernetes {
            inheritFrom 'default'
            defaultContainer 'jnlp'
            yaml '''
apiVersion: v1
kind: Pod
spec:
  activeDeadlineSeconds: 5400
  serviceAccountName: jenkins-admin
  containers:
  - name: python
    image: python:3.12-alpine
    command: ["cat"]
    tty: true
  - name: kubectl
    image: bitnami/kubectl:latest
    command: ["/bin/sh", "-c", "while true; do sleep 30; done"]
    tty: true
    securityContext:
      runAsUser: 0
  - name: jnlp
    image: jenkins/inbound-agent:3309.v27b_9314fd1a_4-1-jdk21
'''
        }
    }
    options {
        timestamps()
        disableConcurrentBuilds()
        timeout(time: 85, unit: 'MINUTES')
    }
    stages {
        stage('Wait for GitHub Actions') {
            steps {
                container('python') {
                    withCredentials([string(credentialsId: 'GITHUB_TOKEN', variable: 'GITHUB_TOKEN')]) {
                        sh 'rm -f deploy-commit && python scripts/deploy_wait.py'
                    }
                }
            }
        }
        stage('Deploy Rust consumer') {
            when { expression { fileExists('deploy-commit') } }
            steps {
                container('kubectl') {
                    sh '''
                        set -eu
                        commit="$(cat deploy-commit)"
                        java_replicas="$(kubectl get deployment ty-multiverse-consumer -o jsonpath='{.spec.replicas}')"
                        rust_replicas="$(kubectl get deployment ty-multiverse-consumer-rs -o jsonpath='{.spec.replicas}')"
                        if [ "$java_replicas" != "0" ] || [ "$rust_replicas" != "1" ]; then
                            echo "Consumer replicas indicate a rollback or maintenance; stopping deployment."
                            exit 1
                        fi
                        kubectl set image deployment/ty-multiverse-consumer-rs "ty-multiverse-consumer-rs=ghcr.io/vinskao/ty-multiverse-consumer-rs:sha-$(printf '%s' "$commit" | cut -c1-12)"
                        kubectl rollout status deployment/ty-multiverse-consumer-rs --timeout=300s
                    '''
                }
            }
        }
    }
}
