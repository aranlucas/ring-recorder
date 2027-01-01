# Changelog

## [1.2.2](https://github.com/aranlucas/ring-recorder/compare/v1.2.1...v1.2.2) (2027-01-01)


### Bug Fixes

* stop a stuck recorder from blocking later clips ([#32](https://github.com/aranlucas/ring-recorder/issues/32)) ([97c56b8](https://github.com/aranlucas/ring-recorder/commit/97c56b883d50842ac470b701cfd8cd0cb363215d))
* stop repeat recordings and check free space on demand ([#35](https://github.com/aranlucas/ring-recorder/issues/35)) ([bd5482c](https://github.com/aranlucas/ring-recorder/commit/bd5482c8885abf881b07a9802a22d0352893d75d))

## [1.2.1](https://github.com/aranlucas/ring-recorder/compare/v1.2.0...v1.2.1) (2026-12-27)


### Bug Fixes

* start recording on a fresh install and keep doorbell follow-ups ([#30](https://github.com/aranlucas/ring-recorder/issues/30)) ([59bebb9](https://github.com/aranlucas/ring-recorder/commit/59bebb95d75c2b76dc3e3ec1978664305461b25d))

## [1.2.0](https://github.com/aranlucas/ring-recorder/compare/v1.1.0...v1.2.0) (2026-12-26)


### Features

* load dev variables through varlock and Infisical ([#18](https://github.com/aranlucas/ring-recorder/issues/18)) ([e4bff4f](https://github.com/aranlucas/ring-recorder/commit/e4bff4f9d123adcb9553d4ff068e74e45c39f803))


### Bug Fixes

* check the clip length before recording on demand ([#26](https://github.com/aranlucas/ring-recorder/issues/26)) ([13938d9](https://github.com/aranlucas/ring-recorder/commit/13938d90c1f7352dc4d4500d74b73fffbeab1bbc))
* check the clip lengths at start and ignore empty notify entries ([#25](https://github.com/aranlucas/ring-recorder/issues/25)) ([81cde66](https://github.com/aranlucas/ring-recorder/commit/81cde668f199f0849e86d0a9785ae7955d9b09dc))
* create the clips folder when it is missing ([#21](https://github.com/aranlucas/ring-recorder/issues/21)) ([07df89f](https://github.com/aranlucas/ring-recorder/commit/07df89f886181437aca1279baebc5e8d5249c47e))

## [1.1.0](https://github.com/aranlucas/ring-recorder/compare/v1.0.0...v1.1.0) (2026-12-23)


### Features

* add --health, release-please releases, native checks and a cleanup fix ([#12](https://github.com/aranlucas/ring-recorder/issues/12)) ([88faae0](https://github.com/aranlucas/ring-recorder/commit/88faae0cab0198e895ca55812dd09cf5eec7db24))
