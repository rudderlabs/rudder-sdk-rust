# Changelog

## [2.0.3](https://github.com/rudderlabs/rudder-sdk-rust/compare/v2.0.2...v2.0.3) (2026-12-18)


### Miscellaneous

* enforce 45% line coverage in the coverage workflow ([#58](https://github.com/rudderlabs/rudder-sdk-rust/issues/58)) ([38f27fe](https://github.com/rudderlabs/rudder-sdk-rust/commit/38f27feb090c8e31cffba219c42c7ce858596ad1))
* fail the coverage check when the sonarcloud scan fails ([#60](https://github.com/rudderlabs/rudder-sdk-rust/issues/60)) ([e3e0a81](https://github.com/rudderlabs/rudder-sdk-rust/commit/e3e0a8170614801b0f9e3908587985ec7e37f362))
* run tests on linux and macos ([#61](https://github.com/rudderlabs/rudder-sdk-rust/issues/61)) ([652cfb4](https://github.com/rudderlabs/rudder-sdk-rust/commit/652cfb439f8384a3cf2cb9f67c1605f01313a21a))

## [2.0.2](https://github.com/rudderlabs/rudder-sdk-rust/compare/v2.0.1...v2.0.2) (2026-12-08)


### Dependencies

* upgrade clap to 4 to remove atty ([#51](https://github.com/rudderlabs/rudder-sdk-rust/issues/51)) ([b44db2c](https://github.com/rudderlabs/rudder-sdk-rust/commit/b44db2c86be2697602dcdf3de55706be662b5a8b))


### Miscellaneous

* apply security-first dependabot policy ([#42](https://github.com/rudderlabs/rudder-sdk-rust/issues/42)) ([9192826](https://github.com/rudderlabs/rudder-sdk-rust/commit/9192826cccc0c60ab755a761d578180efad0979b))
* build example app in ci ([#56](https://github.com/rudderlabs/rudder-sdk-rust/issues/56)) ([713a028](https://github.com/rudderlabs/rudder-sdk-rust/commit/713a028693a65cd3fae5ce0cc2c4fccca7d7c29d))
* **ci:** preserve rust published e2e run diagnostics ([#44](https://github.com/rudderlabs/rudder-sdk-rust/issues/44)) ([d073aa6](https://github.com/rudderlabs/rudder-sdk-rust/commit/d073aa6f4111a6fc7518956d265a9e83151d7b1f))
* collect test coverage ([#48](https://github.com/rudderlabs/rudder-sdk-rust/issues/48)) ([180994b](https://github.com/rudderlabs/rudder-sdk-rust/commit/180994b23ee62e8a612a192fc95231cb0c9bd4c4))
* import rust coverage into sonarcloud ([#50](https://github.com/rudderlabs/rudder-sdk-rust/issues/50)) ([2d75c1e](https://github.com/rudderlabs/rudder-sdk-rust/commit/2d75c1ef886f0601b86eb87a5dcda25f30590a83))
* retain resolved cargo inventory and test feature variants ([#45](https://github.com/rudderlabs/rudder-sdk-rust/issues/45)) ([240edf2](https://github.com/rudderlabs/rudder-sdk-rust/commit/240edf260ab8a49b3b2bb6aa0ed1dce085b5e74f))
* run full live e2e on release prs ([#47](https://github.com/rudderlabs/rudder-sdk-rust/issues/47)) ([16dca90](https://github.com/rudderlabs/rudder-sdk-rust/commit/16dca905b2e27319708d08d5e8f0c62b0cdb56de))
* sdk-5436 update codeowners ([#40](https://github.com/rudderlabs/rudder-sdk-rust/issues/40)) ([22e5685](https://github.com/rudderlabs/rudder-sdk-rust/commit/22e5685b2790aa839a6b9e276b341b835ad9c1c4))
* update e2e action pin ([#49](https://github.com/rudderlabs/rudder-sdk-rust/issues/49)) ([ac75473](https://github.com/rudderlabs/rudder-sdk-rust/commit/ac75473ae0ec46d03098688d7bf39012fa3075e1))
* update readme with new branding images ([#39](https://github.com/rudderlabs/rudder-sdk-rust/issues/39)) ([7af2c1e](https://github.com/rudderlabs/rudder-sdk-rust/commit/7af2c1e7c24d37fb6a282c711e2c5247c2c07a04))
* validate crate packaging in ci ([#55](https://github.com/rudderlabs/rudder-sdk-rust/issues/55)) ([11785df](https://github.com/rudderlabs/rudder-sdk-rust/commit/11785df77e39849aed5c0f6883bfbc5d6b5e2d3a))
* verify published e2e with per-run cleanup ([#46](https://github.com/rudderlabs/rudder-sdk-rust/issues/46)) ([935e9b9](https://github.com/rudderlabs/rudder-sdk-rust/commit/935e9b9c3f81f0b13368a2a0d65eb9eae1b7ce8c))

## [2.0.1](https://github.com/rudderlabs/rudder-sdk-rust/compare/v2.0.0...v2.0.1) (2026-07-22)


### Miscellaneous

* add trusted crates.io publishing workflow ([#36](https://github.com/rudderlabs/rudder-sdk-rust/issues/36)) ([fe44c82](https://github.com/rudderlabs/rudder-sdk-rust/commit/fe44c82f80547f18db087ecb61016a9dc1eeebd6))

## [2.0.0](https://github.com/rudderlabs/rudder-sdk-rust/compare/v1.1.4...v2.0.0) (2026-07-16)


### Features

* add retry handling for rate limits ([#31](https://github.com/rudderlabs/rudder-sdk-rust/issues/31)) ([dac46f5](https://github.com/rudderlabs/rudder-sdk-rust/commit/dac46f51d316cf24ee2a2d8003cd85bd81d99078))


### Miscellaneous

* sdk-4989 migrate rust sdk to release-please ([5bfbe71](https://github.com/rudderlabs/rudder-sdk-rust/commit/5bfbe716f29056c9e6512fe20243e798dfe33263))
* sdk-4989 migrate rust sdk to release-please ([04c4612](https://github.com/rudderlabs/rudder-sdk-rust/commit/04c46127051a6a10a9cd9f7a3cdcd0d73781fd67))

## [1.1.4]

### Bug Fixes

- context precedence ([#27](https://github.com/rudderlabs/rudder-sdk-rust/pull/27))
- context override in batch ([#25](https://github.com/rudderlabs/rudder-sdk-rust/pull/25))

## [1.1.3]

### Bug Fixes

- removed deprecated dependency failure and used thiserror ([#19](https://github.com/rudderlabs/rudder-sdk-rust/pull/19))
