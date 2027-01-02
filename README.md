# >>> Image Sync Operator
[![OpenSSF Scorecard](https://img.shields.io/ossf-scorecard/github.com/apexnorthwest/image-sync-operator?label=openssf+scorecard&style=flat)](https://scorecard.dev/viewer/?uri=github.com/apexnorthwest/image-sync-operator) [![OpenSSF Best Practices](https://www.bestpractices.dev/projects/13927/badge)](https://www.bestpractices.dev/projects/13927) [![Main Branch Build](https://github.com/apexnorthwest/image-sync-operator/actions/workflows/devbuild.yaml/badge.svg)](https://github.com/apexnorthwest/image-sync-operator/actions/workflows/devbuild.yaml) [![CodeQL](https://github.com/apexnorthwest/image-sync-operator/actions/workflows/github-code-scanning/codeql/badge.svg)](https://github.com/apexnorthwest/image-sync-operator/actions/workflows/github-code-scanning/codeql)
 [![Code-Scans](https://github.com/apexnorthwest/image-sync-operator/actions/workflows/codescans.yaml/badge.svg)](https://github.com/apexnorthwest/image-sync-operator/actions/workflows/codescans.yaml) ![GitHub Release](https://img.shields.io/github/v/release/apexnorthwest/image-sync-operator)


This Kubernetes operator is designed with one purpose: To copy container images
from one repository to another, either on demand or on a schedule.

To accomplish this, the operator creates Jobs and CronJobs that leverage Skopeo to perform image replication tasks. A simple Custom Resource is used to configure each sync rule.

The operator fully supports cluster-scoped, namespace-scoped, and multi-namespace-scoped modes. The operator only permits one instance to run in a given namespace to avoid collisions.

## Usage
This project is still a work in progress, and is being actively developed. We now consider the project
to be in beta status and as such encourage the use of this project for non-critical workloads and would be
very happy to get bug reports for any discovered issues.

Usage guide can be found in the [docs](https://apexnorthwest.github.io/image-sync-operator)

Note for migrating from versions < 0.3 if you're using `extraSkopeoArguments`:  
`spec.extraSkopeoArguments` now only accepts whitespace-separated options such as
`--format=oci` and bare boolean flags such as `--remove-signatures`. Values may
contain letters, digits, `.`, `_`, `:`, `/`, `@`, `+`, `%`, `,`, `=`, and `-`.
Shell quoting and expansions are not supported. Existing options written as
`--flag value` must be changed to `--flag=value`. Skopeo validates whether a
given option is supported and whether it requires a value.

Additional security note:  
Creating an ImageSync can cause the operator to mount (and thus potentially exfiltrate) registry Secrets from the watched Namespace so it's important to restrict who can create ImageSyncs even with these new protections. The rule of thumb is not to let anyone create an ImageSync in a Namespace where you'd not want them to be able to view Secrets.

## Building
Info on how to build the code yourself can be found in the [Contributor Guide](CONTRIBUTING.md)

With that said, simply checking out the code and building from the Dockerfile with your preferred
build tool generally works as you'd expect it to. The Dockerfile build supports x86_64 and aarch64 Linux platforms.

## Bug Reports and Feature Requests
We welcome all feedback and bug reports. All such reports and requests should be created in the Issues on this repository. At all times you should follow the [code of conduct](CODE_OF_CONDUCT.md).

You should include the following information in all bug reports or support requests:
- Version of the operator image you're using (hash or tag)
- All logs from the operator pod as well as any Job pods related to the issue.  
  Ideally, you will enable `RUST_BACKTRACE=full` in the env vars of the pods. You may have to manually edit the pods to enable it.
- Detailed steps of how to reproduce the issue. This includes the operator config as passed to your helm chart as well as the ImageSync that produces the error. Please sanitize any sensitive or private information.

For all feature requests, please provide the version of the operator you're currently using and an example of what you'd like the feature to look like once implemented.

For example, if you wanted to have an extra field on the CR to perform some extra task, then you should show what that field would look like.

## Contributing
You may find our [code of conduct](CODE_OF_CONDUCT.md) and [contributor guidelines](CONTRIBUTING.md)
in this repo. We expect everyone to follow the guidelines and policies to ensure a positive,
productive, and enjoyable experience for all involved.

## Release Security

Charts in the [Pages chart repository](https://apexnorthwest.github.io/image-sync-operator/charts/)
have detached PGP signatures. OCI charts and container images are signed with
Cosign. The public keys are in `releases.asc` and `cosign.pub` in this repo.
After a release is published, verify it with:

```sh
curl -LO https://raw.githubusercontent.com/apexnorthwest/image-sync-operator/refs/heads/main/cosign.pub
cosign verify --key cosign.pub ghcr.io/apexnorthwest/image-sync-operator:0.3.0
cosign verify --key cosign.pub ghcr.io/apexnorthwest/charts/image-sync-operator:0.3.0

curl -LO https://raw.githubusercontent.com/apexnorthwest/image-sync-operator/refs/heads/main/releases.asc
gpg --import releases.asc
curl -LO https://apexnorthwest.github.io/image-sync-operator/charts/image-sync-operator-0.3.0.tgz
curl -LO https://apexnorthwest.github.io/image-sync-operator/charts/image-sync-operator-0.3.0.tgz.sig
gpg --verify image-sync-operator-0.3.0.tgz.sig image-sync-operator-0.3.0.tgz
```

The PGP fingerprint is `7C3165A81E6E0F5452473731536EB5AC1BB52D60`.
GPG may warn that the key is not cross-trusted. As long as the key fingerprint matches you can safely ignore that warning.

## License
Copyright 2026 Apex Northwest

```
Licensed under the Apache License, Version 2.0 (the "License");
you may not use this file except in compliance with the License.
You may obtain a copy of the License at

    http://www.apache.org/licenses/LICENSE-2.0

Unless required by applicable law or agreed to in writing, software
distributed under the License is distributed on an "AS IS" BASIS,
WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
See the License for the specific language governing permissions and
limitations under the License.
```