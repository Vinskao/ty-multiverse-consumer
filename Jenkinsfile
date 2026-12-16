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
    parameters {
        booleanParam(name: 'ROLLBACK_DRILL', defaultValue: false,
            description: 'Force the smoke check to fail after deploying, to prove the automatic rollback works. Leaves the project red.')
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
                        sh scripts/rollback_previous.sh record ty-multiverse-consumer-rs ty-multiverse-consumer-rs default || true
                        kubectl set image deployment/ty-multiverse-consumer-rs "ty-multiverse-consumer-rs=ghcr.io/vinskao/ty-multiverse-consumer-rs:sha-$(printf '%s' "$commit" | cut -c1-12)"
                        kubectl rollout status deployment/ty-multiverse-consumer-rs --timeout=300s
                    '''
                }
            }
        }
        stage('Smoke test production') {
            when { expression { fileExists('deploy-commit') } }
            steps {
                container('kubectl') {
                    // Every queue the Rust consumer subscribes to (Queue::ALL) must have a consumer attached.
                    // Rollout status only says the pod is Ready; this proves it is actually reading the queues.
                    script {
                        if (params.ROLLBACK_DRILL) { error('Rollback drill: forcing the smoke check to fail') }
                    }
                    sh '''
                        queues="people-get-all people-get-by-name people-get-names people-insert people-insert-multiple people-update people-delete-all people-batch-damage weapon-get-all weapon-get-by-name weapon-get-by-owner weapon-exists weapon-save weapon-delete weapon-delete-all"
                        for attempt in 1 2 3 4 5 6 7 8; do
                            if kubectl exec rabbitmq-0 -n default -c rabbitmq -- rabbitmqctl list_queues name consumers 2>/dev/null | sh scripts/smoke_queues.sh $queues; then exit 0; fi
                            echo "attempt $attempt failed; waiting 15s"; sleep 15
                        done
                        exit 1
                    '''
                }
            }
            post {
                failure {
                    container('kubectl') {
                        sh 'sh scripts/rollback_previous.sh restore ty-multiverse-consumer-rs ty-multiverse-consumer-rs default'
                    }
                }
            }
        }
    }
}
