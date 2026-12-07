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
    image: docker.io/library/python:3.12-alpine
    command: ["cat"]
    tty: true
  - name: kubectl
    image: docker.io/bitnami/kubectl:latest
    command: ["/bin/sh", "-c", "while true; do sleep 30; done"]
    tty: true
    securityContext:
      runAsUser: 0
  - name: jnlp
    image: docker.io/jenkins/inbound-agent:3309.v27b_9314fd1a_4-1-jdk21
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
                        rust_replicas="$(kubectl get deployment ty-multiverse-consumer-rs -o jsonpath='{.spec.replicas}')"
                        if [ "$rust_replicas" != "1" ]; then
                            echo "The Rust consumer is scaled away from 1 (maintenance); stopping deployment."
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
