# Changelog

## [0.20.2](https://github.com/benletchford/m68k-rs/compare/m68k-v0.20.1...m68k-v0.20.2) (2027-01-02)


### Bug Fixes

* **68040:** overlay FPIARCU bits on busy FSAVE shadow FPSR without copying FPSR ([#375](https://github.com/benletchford/m68k-rs/issues/375)) ([ac0bfdc](https://github.com/benletchford/m68k-rs/commit/ac0bfdc88348934a8c1ecabbe9599911ec97e85b))
* **68060:** apply selected rounding precision exponent limits ([#377](https://github.com/benletchford/m68k-rs/issues/377)) ([a894db3](https://github.com/benletchford/m68k-rs/commit/a894db36169ff73bdc9f601a89ab477e64e599ab))
* **mmu:** route AccessLevelViolation fetch faults to Bus Error ([#378](https://github.com/benletchford/m68k-rs/issues/378)) ([11eb51a](https://github.com/benletchford/m68k-rs/commit/11eb51a18b2d2aae7ccfdd46e7044598d274f774))

## [0.20.1](https://github.com/benletchford/m68k-rs/compare/m68k-v0.20.0...m68k-v0.20.1) (2026-12-31)


### Bug Fixes

* **68040:** preserve the FSAVE exception byte for subnormal FMUL.D sources ([769fa53](https://github.com/benletchford/m68k-rs/commit/769fa53b36ab66782992a3ba55a6c3207e7935d0))
* **68040:** retain instruction address bits in subnormal FMUL.D frames ([ab1abb9](https://github.com/benletchford/m68k-rs/commit/ab1abb983be38e4b3994d4c13cbfcc0b2eb67953))
* **68040:** time FSGLMUL and FSGLDIV like FMUL and FDIV ([68f6f4a](https://github.com/benletchford/m68k-rs/commit/68f6f4a10ac4e536ebfb8c983f557afb4e2d37af))

## [0.20.0](https://github.com/benletchford/m68k-rs/compare/m68k-v0.19.0...m68k-v0.20.0) (2026-12-24)


### Features

* **68000:** let the bus time the first IPL poll on STOP ([8472a83](https://github.com/benletchford/m68k-rs/commit/8472a83423c03e268679caffe67a102d32a919e3))
* **68000:** signal Bcc and DBcc fallthrough before the refill ([f4a8cc1](https://github.com/benletchford/m68k-rs/commit/f4a8cc1f65f6deed7ea197d70efc6932cea5d4d3))
* **bus:** use the latched IPL at the end of a single step ([c67b5f6](https://github.com/benletchford/m68k-rs/commit/c67b5f62ddba307164d0c1caa4cb1062efd6f0eb))
* **jit-wasm:** add opt-in WebAssembly region JIT backend ([2abafb0](https://github.com/benletchford/m68k-rs/commit/2abafb05aa389442a382cce2540143db3e3d9550))


### Bug Fixes

* **68000:** accept a higher sampled interrupt during handler refill ([59f68f7](https://github.com/benletchford/m68k-rs/commit/59f68f78afebd9b9ccb21d0eabe43e9ead8bcd84))
* **68000:** fetch the first JSR target word before pushing the return PC ([fef299e](https://github.com/benletchford/m68k-rs/commit/fef299ed7a8f39d1eec698003704476ca1f43e20))
* **68000:** sync register shift clocks before interrupt entry ([29475fa](https://github.com/benletchford/m68k-rs/commit/29475fafa7591ebb5859a5f5c589310183f3eb38))
* **68040:** do not repeat completed accesses after a write fault ([547e6f1](https://github.com/benletchford/m68k-rs/commit/547e6f10c9a2f662a1a655b99a1ddd16b9cd89c0))
* **68040:** retain the sticky bit in overflow state frames ([435a93d](https://github.com/benletchford/m68k-rs/commit/435a93d74edf0df7ca5c813bf23ea387a3d29838))
* **68040:** save numeric unit exception flags in busy frames ([fb17535](https://github.com/benletchford/m68k-rs/commit/fb1753536e949cd4c37550cf337980257ab95a4e))
* **68040:** trace cache, STOP and FPU synchronization under T0 ([103439d](https://github.com/benletchford/m68k-rs/commit/103439db68277b977e9070987ab4a37cf2eff4be))
* **68060:** do not bill RTE and exceptions by distance ([c5f6709](https://github.com/benletchford/m68k-rs/commit/c5f67097e0f3a213b358d0b922e68e239794d47e))
* **68060:** keep HALT latched until reset ([8420314](https://github.com/benletchford/m68k-rs/commit/8420314cde626a426dc4d9b795d4a4431d65600e))
* **cpu:** count interrupt cycles and resume from STOP in step ([f391184](https://github.com/benletchford/m68k-rs/commit/f391184ca6a2c9b45cc4fa7cdfa28ad4402205f6))
* **cpu:** halt on odd bus and address error handlers ([5b9d1f0](https://github.com/benletchford/m68k-rs/commit/5b9d1f045a3ba593f07f403b67d267cfe3cebf10))
* **cpu:** preserve completed registers on trace stacking faults ([c10e60e](https://github.com/benletchford/m68k-rs/commit/c10e60e795c95fed80848c48c06de21cd20eda6b))
* **cpu:** refuse illegal register forms in run_batch ([9f94678](https://github.com/benletchford/m68k-rs/commit/9f94678b38f91f9ea932fbe1c4dc068b9a2c7708))
* **cpu:** trace a taken DBcc and RTE under T0 ([a5d15ac](https://github.com/benletchford/m68k-rs/commit/a5d15acae27e037fa4f342d60b45dd5a7fd30f8a))
* **cpu:** translate 68040 and 68060 address error frames ([0201c1b](https://github.com/benletchford/m68k-rs/commit/0201c1b50767c40be67a350b8abd403be315b4d4))
* **cpu:** wake a stopped CPU on batch entry ([5f4899d](https://github.com/benletchford/m68k-rs/commit/5f4899d5ce6a778cd91b79bee27558044761fdca))
* **fpu:** apply 68040 exponent limits at the selected precision ([2de671b](https://github.com/benletchford/m68k-rs/commit/2de671bfa0892882df41da2f15d6bc9dfd4d4323))
* **fpu:** compare same-sign infinities equally regardless of integer bit ([a47d4f8](https://github.com/benletchford/m68k-rs/commit/a47d4f82fff11dd690372e3b5c9e984dc938615b))
* **fpu:** fetch the command word through instruction translation ([3b1f71e](https://github.com/benletchford/m68k-rs/commit/3b1f71e77f38c2e73f93d2e37aa8e678890456eb))
* **fpu:** preserve 68040 floating point state across operand faults ([d1d9e42](https://github.com/benletchford/m68k-rs/commit/d1d9e423c79f4eaa04fbc54a3f2ca74c7708a1cd))
* **fpu:** preserve underflow for tiny single and double transcendental results ([afc7f17](https://github.com/benletchford/m68k-rs/commit/afc7f178087490926becfc7930ecc9c4b0c87a7b))
* **fpu:** reject PC-relative FMOVE and FMOVEM destinations ([bb6af4a](https://github.com/benletchford/m68k-rs/commit/bb6af4a05331086e48021a3471b45e80ea9e8d10))
* **fpu:** restore the 68040 null state on reset ([d0d2871](https://github.com/benletchford/m68k-rs/commit/d0d28713f65e58f9041a84627dd30b5cc989635b))
* **fpu:** return exact logarithms for powers of two and ten ([581092e](https://github.com/benletchford/m68k-rs/commit/581092e1765af191d5f22a77dae5ad27757cdc8c))
* **fpu:** round large transcendental operands without intermediate overflow ([8f0c39d](https://github.com/benletchford/m68k-rs/commit/8f0c39d716c74ffeac8eca973400979edf4157d4))
* **fpu:** store high NaN mantissa bits on 68040 integer moves ([7efd3e4](https://github.com/benletchford/m68k-rs/commit/7efd3e47aa5cc2f57b2d03003a7000fe5d5e0aa2))
* **fpu:** validate 68040 addressing modes before operand access ([c588184](https://github.com/benletchford/m68k-rs/commit/c588184f1e16a1a64f383ae83d2a50d118ef399f))
* **mmu:** keep the MMU register when a PMOVE operand read faults ([3adfcb7](https://github.com/benletchford/m68k-rs/commit/3adfcb783177e042a3e2b7720d13b1cf137f65ce))
* **mmu:** split 68040 and 68060 instruction and data translation caches ([2564d48](https://github.com/benletchford/m68k-rs/commit/2564d48b0fd3af559a35de288e0f9e86cb22b3ca))


### Performance Improvements

* **jit-wasm:** detect hot loop heads and expand 68K instruction coverage ([5481148](https://github.com/benletchford/m68k-rs/commit/5481148fa4b8dc71814b72d76127dcdae9130ef6))

## [0.19.0](https://github.com/benletchford/m68k-rs/compare/m68k-v0.18.4...m68k-v0.19.0) (2026-12-15)


### Features

* **fpu:** emulate operand-dependent data traps on the 68040 and 68060 ([#304](https://github.com/benletchford/m68k-rs/issues/304)) ([596848a](https://github.com/benletchford/m68k-rs/commit/596848ab2aae6374988dfb90f5ba51629be4da57))
* **jit:** add opt-in jit-no-verifier feature for release builds ([0e73a44](https://github.com/benletchford/m68k-rs/commit/0e73a44fba1c1a0957690b4f2f86ba961fb6636d))
* **timing:** take the wait states of the 68020 and 68030 from the host ([#306](https://github.com/benletchford/m68k-rs/issues/306)) ([9e57810](https://github.com/benletchford/m68k-rs/commit/9e57810a9236d5ebe4d786c6894cc56051e046d7))


### Bug Fixes

* **timing:** model 68020 and 68030 instruction clocks separately ([#305](https://github.com/benletchford/m68k-rs/issues/305)) ([efe8661](https://github.com/benletchford/m68k-rs/commit/efe86614bc32affeacab59956d8906fbcf8b951e))
* **timing:** model 68040 instruction and floating-point pipeline clocks ([c291c4b](https://github.com/benletchford/m68k-rs/commit/c291c4b009af7f443f7ff9cd4581ea64813a52a4))
* **timing:** model 68060 instruction timing and pipeline overlap ([a4991d7](https://github.com/benletchford/m68k-rs/commit/a4991d78f28730c175abf1f5671adb143dc4fae2))


### Performance Improvements

* **batch:** compare up to four watched PCs directly ([#290](https://github.com/benletchford/m68k-rs/issues/290)) ([02c7b27](https://github.com/benletchford/m68k-rs/commit/02c7b27f5cf9d90525e84c2c11a67cacf0d63746))
* **batch:** let decoded memory ops use a tracked window ([#284](https://github.com/benletchford/m68k-rs/issues/284)) ([8bf3a35](https://github.com/benletchford/m68k-rs/commit/8bf3a354255f1200e45356dc584a778ba4b7a029))
* **batch:** store register-indirect copies directly where the filter clears both pages ([#288](https://github.com/benletchford/m68k-rs/issues/288)) ([8e18e3f](https://github.com/benletchford/m68k-rs/commit/8e18e3f89af41ae8c97932fe79566bf734d7b5d3))
* **jit:** admit four extension words and indexed memory operations ([f7cceb4](https://github.com/benletchford/m68k-rs/commit/f7cceb47d7e9011e87c885c02e23c7a8ed2474b6))
* **trace_jit:** specialize store filter, batch MOVEM.L checks, and reuse Context ([#302](https://github.com/benletchford/m68k-rs/issues/302)) ([cf28080](https://github.com/benletchford/m68k-rs/commit/cf28080367b0a62fe9d8801d2acbb585292e88a7))
* **trace:** admit absolute-address operands and three related forms ([#285](https://github.com/benletchford/m68k-rs/issues/285)) ([1c8ba8c](https://github.com/benletchford/m68k-rs/commit/1c8ba8c53d449793e8bd42c65f8c159de46f66f9))
* **trace:** admit AND/OR/EOR Dn,&lt;ea&gt; through address-register memory forms ([#289](https://github.com/benletchford/m68k-rs/issues/289)) ([4d74d88](https://github.com/benletchford/m68k-rs/commit/4d74d887504c3fec29ef5053b350daa925f678a9))
* **trace:** admit fixed-target JMP and CMPI.B through a displacement ([#287](https://github.com/benletchford/m68k-rs/issues/287)) ([8128df4](https://github.com/benletchford/m68k-rs/commit/8128df4d684370ed64018790a299ed74f2c8531c))
* **trace:** let a recorded callee repeat across calls from one loop ([#291](https://github.com/benletchford/m68k-rs/issues/291)) ([954d80d](https://github.com/benletchford/m68k-rs/commit/954d80dd5691a7910bfc50a78ea11f2e6a03f15d))
* **trace:** make the trace cache two-way set-associative with folded PC indexing ([240c0b6](https://github.com/benletchford/m68k-rs/commit/240c0b613d8f03026a25b40d10c6278795c9e2a1))
* **trace:** raise hot threshold and seed short-prefix trap continuations ([#299](https://github.com/benletchford/m68k-rs/issues/299)) ([32dff95](https://github.com/benletchford/m68k-rs/commit/32dff95faa5044ea33b1f1aeeaa0ea229a5a6772))
* **trace:** skip repeated code validation when bus code-page epoch is unchanged ([#294](https://github.com/benletchford/m68k-rs/issues/294)) ([e0089d7](https://github.com/benletchford/m68k-rs/commit/e0089d7d4981f32fe3ba0f51a1cfe2c9bae078a1))

## [0.18.4](https://github.com/benletchford/m68k-rs/compare/m68k-v0.18.3...m68k-v0.18.4) (2026-11-30)


### Performance Improvements

* **jit:** compile pure polling loops for clocked emulators ([7919463](https://github.com/benletchford/m68k-rs/commit/7919463b7bc437c9032b933dc2547a9ed0376873))
* **jit:** retire a pure poll's budget from one iteration ([62cb119](https://github.com/benletchford/m68k-rs/commit/62cb11990ffaef5b8b46d79f11de1692f1457679))

## [0.18.3](https://github.com/benletchford/m68k-rs/compare/m68k-v0.18.2...m68k-v0.18.3) (2026-11-27)


### Bug Fixes

* **cpu:** time the 68010 from the M68000UM Section 9 tables ([f799d96](https://github.com/benletchford/m68k-rs/commit/f799d96f0067a1e7176581b6ef0ca1bab7ac2c0a))

## [0.18.2](https://github.com/benletchford/m68k-rs/compare/m68k-v0.18.1...m68k-v0.18.2) (2026-11-27)


### Bug Fixes

* **cpu:** match 68000 address-error frames and side effects to A500 measurements ([5bfc48d](https://github.com/benletchford/m68k-rs/commit/5bfc48d384228272873b935957731a5e197331e6))
* **cpu:** order and time the 68010 multiplies and divides ([#277](https://github.com/benletchford/m68k-rs/issues/277)) ([52272f5](https://github.com/benletchford/m68k-rs/commit/52272f5c8958623be7759a927a7a17d3288b0b6d))


### Performance Improvements

* **fpu:** execute hardware arithmetic in the decoded batch loop ([002b849](https://github.com/benletchford/m68k-rs/commit/002b84991d33f23abe117dcd482e2c1bebeb2a41))
* **fpu:** reduce rounding branches and speed up division ([4fb4ad1](https://github.com/benletchford/m68k-rs/commit/4fb4ad1bae8eaf37ad83263089409b3b3c8bbcdf))

## [0.18.1](https://github.com/benletchford/m68k-rs/compare/m68k-v0.18.0...m68k-v0.18.1) (2026-11-25)


### Bug Fixes

* **cpu:** correct the 68010's conditional branch times and MOVE bus order ([ba7dee0](https://github.com/benletchford/m68k-rs/commit/ba7dee0c3cebde4fbb6b4a9318b445a7fdac661b))

## [0.18.0](https://github.com/benletchford/m68k-rs/compare/m68k-v0.17.3...m68k-v0.18.0) (2026-11-24)


### Features

* **cpu:** expose locked operand cycles and preserve MMU replay ([#269](https://github.com/benletchford/m68k-rs/issues/269)) ([5d244ef](https://github.com/benletchford/m68k-rs/commit/5d244ef5a8e501c4c3ee780744af9ddb30f9251e))

## [0.17.3](https://github.com/benletchford/m68k-rs/compare/m68k-v0.17.2...m68k-v0.17.3) (2026-11-22)


### Performance Improvements

* **fpu:** reuse converted 68040 effective address operands ([#267](https://github.com/benletchford/m68k-rs/issues/267)) ([ab6056d](https://github.com/benletchford/m68k-rs/commit/ab6056d740011b34e2467bab1aac2e66d3cbb52c))

## [0.17.2](https://github.com/benletchford/m68k-rs/compare/m68k-v0.17.1...m68k-v0.17.2) (2026-11-22)


### Bug Fixes

* **fpu:** preserve underflow status for tiny normalized operands ([66f1d0d](https://github.com/benletchford/m68k-rs/commit/66f1d0d4fdd6d684b9097cad1c7572250fe37cf4))

## [0.17.1](https://github.com/benletchford/m68k-rs/compare/m68k-v0.17.0...m68k-v0.17.1) (2026-11-18)


### Performance Improvements

* **cpu:** speed up translated memory and indexed operations ([a2ab788](https://github.com/benletchford/m68k-rs/commit/a2ab788fd25b01deba18594ed63e473a8467d3a3))
* **fastmem:** resolve primary-window hits with a single range check ([#260](https://github.com/benletchford/m68k-rs/issues/260)) ([3d32281](https://github.com/benletchford/m68k-rs/commit/3d322818f3041796db3a9e6876c67a790a46992c))
* **fpu:** skip exception bookkeeping when no FP exception can be held ([#262](https://github.com/benletchford/m68k-rs/issues/262)) ([abd8b5b](https://github.com/benletchford/m68k-rs/commit/abd8b5bcd67cc81d0aba7ed38b249a28aa6fe906))
* **fpu:** skip the hold path for masked arithmetic exceptions ([c2fc65b](https://github.com/benletchford/m68k-rs/commit/c2fc65b093ac12c88f619e24ec56930b8ef7823a))

## [0.17.0](https://github.com/benletchford/m68k-rs/compare/m68k-v0.16.1...m68k-v0.17.0) (2026-11-15)


### Features

* **fpu:** save the 68040 state frames and take its arithmetic exceptions ([#245](https://github.com/benletchford/m68k-rs/issues/245)) ([d5b8cc1](https://github.com/benletchford/m68k-rs/commit/d5b8cc1b40ce46b678f534a5b065eaf23539fb57))
* **fpu:** take the 68060's arithmetic and unsupported-operand exceptions and save its EXCP frame ([#249](https://github.com/benletchford/m68k-rs/issues/249)) ([51cfdf8](https://github.com/benletchford/m68k-rs/commit/51cfdf8f4ea015c26ea8bf7ac6f963e8ede46f6f))
* **timing:** let hosts charge 68040 instruction-fetch stalls ([1ec050f](https://github.com/benletchford/m68k-rs/commit/1ec050f252a06d4e6f26146772443680f51e526a))


### Bug Fixes

* **fpu:** convert to packed decimal exactly and by the rounding mode ([#251](https://github.com/benletchford/m68k-rs/issues/251)) ([194dd6b](https://github.com/benletchford/m68k-rs/commit/194dd6bae736839b829b0fad388a8bd33e845643))
* **fpu:** correct rounding, condition codes and inexact reporting ([cd721d5](https://github.com/benletchford/m68k-rs/commit/cd721d5fd87bd3d599342d0cc8f81e8888e5909d))
* **fpu:** give the M68060SP the trap frames it expects for packed and (An)+/-(An) operands ([#250](https://github.com/benletchford/m68k-rs/issues/250)) ([5cc4635](https://github.com/benletchford/m68k-rs/commit/5cc46354b67a4bb4fc5cb5deb407b76acece4c9a))
* **fpu:** keep the payload of a packed decimal NaN ([#254](https://github.com/benletchford/m68k-rs/issues/254)) ([56d2df5](https://github.com/benletchford/m68k-rs/commit/56d2df56eb1094979660a3b16f84bb41f7e1d5bc))
* **fpu:** report the functions of a tiny operand as inexact ([#255](https://github.com/benletchford/m68k-rs/issues/255)) ([d5f5a5b](https://github.com/benletchford/m68k-rs/commit/d5f5a5b1aef3a6b09686410a0f2db46a76631202))
* **fpu:** set UNFL and INEX2 as the coprocessor does and normalize unnormalized operands ([#252](https://github.com/benletchford/m68k-rs/issues/252)) ([c6717ed](https://github.com/benletchford/m68k-rs/commit/c6717ed83a9afaaf72ed03c51d4a0087ad1d4973))
* **fpu:** take enabled 6888x exceptions and validate state frames ([#243](https://github.com/benletchford/m68k-rs/issues/243)) ([0707574](https://github.com/benletchford/m68k-rs/commit/07075749069780d447751fc157e8c2b58a782584))
* **fpu:** take vector 60 for an extended immediate source on the 68060 ([#253](https://github.com/benletchford/m68k-rs/issues/253)) ([f9d8e0e](https://github.com/benletchford/m68k-rs/commit/f9d8e0e9a73d9bec39b2d878003a6c507b4a37e0))
* **fpu:** treat a zero mantissa as zero whatever the exponent ([#244](https://github.com/benletchford/m68k-rs/issues/244)) ([a523916](https://github.com/benletchford/m68k-rs/commit/a5239168229b9459041bd44950f1a53f81be246e))
* **mmu:** model 68030 TT fields, history bits, table limits and PTEST level 0 ([#241](https://github.com/benletchford/m68k-rs/issues/241)) ([6c1cd21](https://github.com/benletchford/m68k-rs/commit/6c1cd21224fee848f575eb7415e6ca9067cce4f3))
* **mmu:** model 68040/68060 TTR matching, history bits, PTEST MMUSR and MA ([1d66497](https://github.com/benletchford/m68k-rs/commit/1d66497d7117b833bab4f4ce3927087576e5e697))

## [0.16.1](https://github.com/benletchford/m68k-rs/compare/m68k-v0.16.0...m68k-v0.16.1) (2026-11-13)


### Bug Fixes

* **cpu:** compute CAS flags as destination minus compare ([8ebf1a3](https://github.com/benletchford/m68k-rs/commit/8ebf1a3bd94aae55844b6c1dc1e6064ef456bc36))
* **cpu:** correct divide carry flags and signed overflow ([3f7b75b](https://github.com/benletchford/m68k-rs/commit/3f7b75b2cecaabf7ce68152965434b2ce0aada5e))
* **cpu:** correct exception tracing and supported stack frames ([a8ebeaf](https://github.com/benletchford/m68k-rs/commit/a8ebeaf03f3a37d1c969708ca42cec2912f4e4d1))
* **cpu:** stack hardware address-error frames for each model ([4c66ee1](https://github.com/benletchford/m68k-rs/commit/4c66ee1ec73355f485355446507c9d1912a72534))
* **fpu:** preserve NaN payloads and mask reserved control bits ([90d2eea](https://github.com/benletchford/m68k-rs/commit/90d2eea9554ca49b6480551df589e8047e8a276f))

## [0.16.0](https://github.com/benletchford/m68k-rs/compare/m68k-v0.15.1...m68k-v0.16.0) (2026-11-05)


### Features

* **fpu:** add an opt-in 68040 unimplemented-instruction trap gate ([#232](https://github.com/benletchford/m68k-rs/issues/232)) ([ec68df4](https://github.com/benletchford/m68k-rs/commit/ec68df482bedb9c6bf50d0a4cb857d332137bafe))


### Bug Fixes

* **jit:** reclaim executable storage after trace eviction ([#196](https://github.com/benletchford/m68k-rs/issues/196)) ([1e2ffd0](https://github.com/benletchford/m68k-rs/commit/1e2ffd0d2a7fbea05d4202e2684669ca9c66ce6c))
* **mmu:** keep 68030 ATC entries across RESET ([#231](https://github.com/benletchford/m68k-rs/issues/231)) ([5cd32cd](https://github.com/benletchford/m68k-rs/commit/5cd32cdbe1cc29240a5777e7b580c3018edb1f27))

## [0.15.1](https://github.com/benletchford/m68k-rs/compare/m68k-v0.15.0...m68k-v0.15.1) (2026-11-01)


### Bug Fixes

* **fpu:** correct FSIN, FCOS and FTAN for large operands ([#227](https://github.com/benletchford/m68k-rs/issues/227)) ([b0e1c25](https://github.com/benletchford/m68k-rs/commit/b0e1c25e1d7c948c539df4c7a45e87ee193fdded))
* **fpu:** report overflow and underflow in FETOX, FSINH and FCOSH ([#228](https://github.com/benletchford/m68k-rs/issues/228)) ([e15f0e3](https://github.com/benletchford/m68k-rs/commit/e15f0e3620bf51af33c0dab54990410d2cfc01c1))
* **fpu:** round moves, keep the sign of zeros and report underflow ([#229](https://github.com/benletchford/m68k-rs/issues/229)) ([69dab47](https://github.com/benletchford/m68k-rs/commit/69dab47ecd276e71523e404d10b82aee96cd0b73))

## [0.15.0](https://github.com/benletchford/m68k-rs/compare/m68k-v0.14.7...m68k-v0.15.0) (2026-10-30)


### Features

* **batch:** expose host synchronization boundaries ([f95e678](https://github.com/benletchford/m68k-rs/commit/f95e678e46fe5cd77b94f87ccf2c90ba15b16f47))
* **fastmem:** support multiple physical regions and read-only ROM ([1d60f0c](https://github.com/benletchford/m68k-rs/commit/1d60f0c107d0c3d87e72e7df2fb5c4c533dcfbe7))

## [0.14.7](https://github.com/benletchford/m68k-rs/compare/m68k-v0.14.6...m68k-v0.14.7) (2026-10-20)


### Bug Fixes

* **cpu:** correct MC68000 division timing and overflow ([7e20ef1](https://github.com/benletchford/m68k-rs/commit/7e20ef1849bd4073543215e76d56f7a36692dc77))
* **cpu:** enter fault handlers from run_batch with the handler state ([12f3d56](https://github.com/benletchford/m68k-rs/commit/12f3d56a858169ef64f43f6097bc69d7466ec6bb))
* **fpu:** correct extended exponent and rounding behavior ([3be19f7](https://github.com/benletchford/m68k-rs/commit/3be19f7aef9c4f29142b4338d0bbc49027f3a234))
* **fpu:** round FMOVE to single, double and integer formats ([8c8a3b4](https://github.com/benletchford/m68k-rs/commit/8c8a3b4397e4fb98e63d803b7d9745bdfb134ca5))
* **jit:** hand cache-control changes to bus before batch fetch ([0103183](https://github.com/benletchford/m68k-rs/commit/01031839a5a26afe38229196bfc4d8dbd6a17ee2))
* **jit:** resume a callee-return link exit at its return address ([8b759a3](https://github.com/benletchford/m68k-rs/commit/8b759a3d0390346814e977a1373f897872fe89df))
* **mmu:** cache 68030 translations in its ATC ([f2960c8](https://github.com/benletchford/m68k-rs/commit/f2960c886c5523e4762b1e695de523842cf575c0))


### Performance Improvements

* **jit:** restore physical decoded batch-loop performance ([296196e](https://github.com/benletchford/m68k-rs/commit/296196ee18b576cabea6079cca11ab5285b0a9b6))
* **jit:** use fastmem window during PMMU translation ([e89523e](https://github.com/benletchford/m68k-rs/commit/e89523ec2835de566d44cab640ef7bb8c9b92b8d))

## [0.14.6](https://github.com/benletchford/m68k-rs/compare/m68k-v0.14.5...m68k-v0.14.6) (2026-10-15)


### Bug Fixes

* **cpu:** model the FPU-less MC68LC060/MC68EC060 PCR ([245de18](https://github.com/benletchford/m68k-rs/commit/245de18a6602f6e2f0b375a39165179c7ea3ac8b))

## [0.14.5](https://github.com/benletchford/m68k-rs/compare/m68k-v0.14.4...m68k-v0.14.5) (2026-10-12)


### Bug Fixes

* **fpu:** execute FINT and FINTRZ natively on the 68060 ([980f79b](https://github.com/benletchford/m68k-rs/commit/980f79b9c6f89d2c714e5db07ffe3829cc9a35f2))

## [0.14.4](https://github.com/benletchford/m68k-rs/compare/m68k-v0.14.3...m68k-v0.14.4) (2026-10-10)


### Bug Fixes

* **fpu:** use twelve-byte MC68060 NULL state frames ([a661575](https://github.com/benletchford/m68k-rs/commit/a6615752924028d476372ac3eb06812a868aa299))

## [0.14.3](https://github.com/benletchford/m68k-rs/compare/m68k-v0.14.2...m68k-v0.14.3) (2026-09-24)


### Performance Improvements

* **jit:** grow native regions with hot handler arms ([#190](https://github.com/benletchford/m68k-rs/issues/190)) ([385d712](https://github.com/benletchford/m68k-rs/commit/385d7120532182114f74f6612fea0091668a5383))
* **jit:** keep guest registers and flags in native values within a trace ([#191](https://github.com/benletchford/m68k-rs/issues/191)) ([933c1c2](https://github.com/benletchford/m68k-rs/commit/933c1c2bca4d8f789b2405102f62ff2a34d2cb4e))

## [0.14.2](https://github.com/benletchford/m68k-rs/compare/m68k-v0.14.1...m68k-v0.14.2) (2026-09-23)


### Performance Improvements

* **jit:** let tracked-window stores skip the bus when the host proves them plain ([#188](https://github.com/benletchford/m68k-rs/issues/188)) ([31c72a0](https://github.com/benletchford/m68k-rs/commit/31c72a06b6b2924bf1a160c57464ad69690ed7bb))

## [0.14.1](https://github.com/benletchford/m68k-rs/compare/m68k-v0.14.0...m68k-v0.14.1) (2026-09-23)


### Bug Fixes

* **cpu:** reset stale flow state before interpreted instructions ([#183](https://github.com/benletchford/m68k-rs/issues/183)) ([bfa30c5](https://github.com/benletchford/m68k-rs/commit/bfa30c59bd258010497bd4767d64afcb51b08aa8))


### Performance Improvements

* **jit:** add opt-in inlining of native dispatch regions ([#184](https://github.com/benletchford/m68k-rs/issues/184)) ([c764b5f](https://github.com/benletchford/m68k-rs/commit/c764b5f9ea787ae54583042ccf986b2adc71112f))
* **jit:** compile opt-in native regions in the background ([#185](https://github.com/benletchford/m68k-rs/issues/185)) ([be397a7](https://github.com/benletchford/m68k-rs/commit/be397a70fab145ab38235bf1714cf478e4a06e1b))
* **jit:** enable background regions by default on x86-64 ([#186](https://github.com/benletchford/m68k-rs/issues/186)) ([438edd8](https://github.com/benletchford/m68k-rs/commit/438edd8199b44757306d0d68f4e8a28d5c90a345))

## [0.14.0](https://github.com/benletchford/m68k-rs/compare/m68k-v0.13.0...m68k-v0.14.0) (2026-09-19)


### Features

* **jit:** support observed writes in native memory traces ([47da649](https://github.com/benletchford/m68k-rs/commit/47da649313c8ffd63ef53ecb63c4a6933fd79ec7))

## [0.13.0](https://github.com/benletchford/m68k-rs/compare/m68k-v0.12.1...m68k-v0.13.0) (2026-09-07)


### Features

* expose memory copy provenance to observing buses ([c6d65f4](https://github.com/benletchford/m68k-rs/commit/c6d65f4553c671aea5e488f3ad4e67888ba0b75e))


### Performance Improvements

* keep recorder checks and register reads inline ([f62d228](https://github.com/benletchford/m68k-rs/commit/f62d2284dea2bf607501bf4ab84fecb8941334fd))
* **trace:** bypass admission for compiled exits ([3db98cf](https://github.com/benletchford/m68k-rs/commit/3db98cf35399b950bd914b323c2b9d737e00f89c))
* **trace:** compile absolute-byte immediate compares ([12f309b](https://github.com/benletchford/m68k-rs/commit/12f309b7501996f059821a76126b8d31ec3c737d))
* **trace:** compile displacement indirect calls ([4c06797](https://github.com/benletchford/m68k-rs/commit/4c06797bcf370d23f63632161fcd1f2adb81e616))
* **trace:** compile indexed byte AND-immediate loops ([649468e](https://github.com/benletchford/m68k-rs/commit/649468e0e0473e19087abcb101f66e564368adf4))
* **trace:** compile PC-relative LEA ([fdd6700](https://github.com/benletchford/m68k-rs/commit/fdd6700cc6a8ee6e87cafb98ea1f49dec95109b8))
* **trace:** compile register-indirect jumps ([8e89a40](https://github.com/benletchford/m68k-rs/commit/8e89a40b26a4ca6c15a6f30b7fc6fdc8329cdc4f))
* **trace:** exit at nested forward calls ([c3a5072](https://github.com/benletchford/m68k-rs/commit/c3a5072d8b1e4e11cff2d947ef77a031aebeaccb))
* **trace:** follow guarded indirect jumps ([798a20a](https://github.com/benletchford/m68k-rs/commit/798a20a4b7597a932f1938986625e217640e3c57))
* **trace:** generate the hot 50-byte validator ([5420742](https://github.com/benletchford/m68k-rs/commit/54207424caff9182b2850832a4a6af4c1355d161))
* **trace:** salvage indexed-dispatch prefixes at call spans ([d2b9bc1](https://github.com/benletchford/m68k-rs/commit/d2b9bc1b3b1cbf82ff42a659750c3494445d2553))
* **trace:** specialize code validation by segment width ([c8e57b9](https://github.com/benletchford/m68k-rs/commit/c8e57b9a842ee5e1dc6c242e9775a5384b361344))
* **trace:** specialize common validation segment counts ([ef4f446](https://github.com/benletchford/m68k-rs/commit/ef4f446dd8f919bfcbddb3d708d1cf01903f63b3))
* **trace:** specialize hot validation lengths ([39c929b](https://github.com/benletchford/m68k-rs/commit/39c929b42247b3befd05af52407db758e49aca87))
* **trace:** specialize small watch lists ([1cf40fa](https://github.com/benletchford/m68k-rs/commit/1cf40fa53abcd416f0a440217b583bee317ce0cb))
* **trace:** tag guarded exits in generated code ([3c02c10](https://github.com/benletchford/m68k-rs/commit/3c02c1075fa298e568ed57f5499f3196d5eed457))
* **trace:** validate generated traces once per entry ([d7d57ce](https://github.com/benletchford/m68k-rs/commit/d7d57ce60238698d89b447e962055206628e90a4))

## [0.12.1](https://github.com/benletchford/m68k-rs/compare/m68k-v0.12.0...m68k-v0.12.1) (2026-09-02)


### Performance Improvements

* **decode:** decoded fast paths for immediate register bit ops, LINK/UNLK, and MOVEM.L pre/post-increment ([#162](https://github.com/benletchford/m68k-rs/issues/162)) ([3afaafa](https://github.com/benletchford/m68k-rs/commit/3afaafa248a9b16278838d225bdf3afe47c6f0db))
* **trace:** defer cold independent linear regions ([#163](https://github.com/benletchford/m68k-rs/issues/163)) ([aa8aef1](https://github.com/benletchford/m68k-rs/commit/aa8aef1f64c3258fab4996fc7f3dfe3697cf9786))
* **trace:** scope the guarded stack-frame gate to portable execution ([#161](https://github.com/benletchford/m68k-rs/issues/161)) ([c73c4cd](https://github.com/benletchford/m68k-rs/commit/c73c4cd0bb2fa76f4e789a21a9282830d28665f6))

## [0.12.0](https://github.com/benletchford/m68k-rs/compare/m68k-v0.11.6...m68k-v0.12.0) (2026-09-02)


### Features

* real-hardware timing models for the 68030 and 68040 ([#160](https://github.com/benletchford/m68k-rs/issues/160)) ([51aab10](https://github.com/benletchford/m68k-rs/commit/51aab10d84c87c05d88039ec238dee986e244644))

## [0.11.6](https://github.com/benletchford/m68k-rs/compare/m68k-v0.11.5...m68k-v0.11.6) (2026-08-28)


### Bug Fixes

* emit 68040 format-2 address-error frames ([#158](https://github.com/benletchford/m68k-rs/issues/158)) ([d0b53b5](https://github.com/benletchford/m68k-rs/commit/d0b53b5baf56630d1b64d67a42acf3e965fd3780))

## [0.11.5](https://github.com/benletchford/m68k-rs/compare/m68k-v0.11.4...m68k-v0.11.5) (2026-08-28)


### Bug Fixes

* **trace:** keep guarded stack frame paths decoded ([#155](https://github.com/benletchford/m68k-rs/issues/155)) ([c7b2f4c](https://github.com/benletchford/m68k-rs/commit/c7b2f4c61a74f83894bc6e49987f1c15453fe88c))

## [0.11.4](https://github.com/benletchford/m68k-rs/compare/m68k-v0.11.3...m68k-v0.11.4) (2026-08-28)


### Bug Fixes

* **m68k:** align immediate bit trace timing ([#152](https://github.com/benletchford/m68k-rs/issues/152)) ([6bc1272](https://github.com/benletchford/m68k-rs/commit/6bc127282da24e2d6947c5bf1d6a2eb2635194dc))

## [0.11.3](https://github.com/benletchford/m68k-rs/compare/m68k-v0.11.2...m68k-v0.11.3) (2026-08-28)


### Bug Fixes

* preserve indirect TST in portable traces ([#150](https://github.com/benletchford/m68k-rs/issues/150)) ([68b4d00](https://github.com/benletchford/m68k-rs/commit/68b4d0021957a7471f0b62eaeb582ca3c81b8b4e))

## [0.11.2](https://github.com/benletchford/m68k-rs/compare/m68k-v0.11.1...m68k-v0.11.2) (2026-08-26)


### Performance Improvements

* **jit:** admit ADDA memory sources and immediate register bit operations ([5add08b](https://github.com/benletchford/m68k-rs/commit/5add08b0f7e2cedc197821f4dc58ab189ca55abf))
* **jit:** bare RTS/RTD becomes a dynamic-exit trace terminal ([4c29568](https://github.com/benletchford/m68k-rs/commit/4c29568d387f70d38e237973b21b2c18709c8f27))
* **jit:** expand traces with effective-address ops and short-branch if-conversion ([2389334](https://github.com/benletchford/m68k-rs/commit/23893346f70cefd93fc4c189f0cce229020fdf99))
* **jit:** scope the memory-ALU amortization refusal to short regions ([386eee9](https://github.com/benletchford/m68k-rs/commit/386eee97932ffd7425e32b8ba6dd3da89ba7debb))
* **jit:** trace through bytecode dispatchers ([86e698a](https://github.com/benletchford/m68k-rs/commit/86e698a4b355df75038903983ba231597c2ebceb))

## [0.11.1](https://github.com/benletchford/m68k-rs/compare/m68k-v0.11.0...m68k-v0.11.1) (2026-08-26)


### Bug Fixes

* **cpu:** RTD raises change_of_flow so T0 trace sees it ([05fafbf](https://github.com/benletchford/m68k-rs/commit/05fafbfbd79c0ff40cee835b69c8aa9af7b59552))


### Performance Improvements

* **jit:** compile trap-punctuated segments via TrapExit terminals ([1e81706](https://github.com/benletchford/m68k-rs/commit/1e817060336fafff3bd216b4d20f364b18482dfb))

## [0.11.0](https://github.com/benletchford/m68k-rs/compare/m68k-v0.10.14...m68k-v0.11.0) (2026-08-20)


### Features

* **profile:** add per-head chained-call and retirement counters ([dea0b11](https://github.com/benletchford/m68k-rs/commit/dea0b1170c7be3271300fa06e822bf919a051ea6))


### Bug Fixes

* **jit:** use initialized TLS in rejection tests ([416198e](https://github.com/benletchford/m68k-rs/commit/416198ef6f7abb019fa4abde4f0373f66677f0da))


### Performance Improvements

* admit long register-mask MOVEM push/pop into traces ([#111](https://github.com/benletchford/m68k-rs/issues/111)) ([db55299](https://github.com/benletchford/m68k-rs/commit/db55299089cfe45dfbdd91b26ce151b9ea220e66))
* admit the profiled small forms (PEA abs, CMPI.W d16, MOVE #imm,Dn) ([345f8fd](https://github.com/benletchford/m68k-rs/commit/345f8fd622e558ea9e46753c3551dc99dacd0d43))
* **jit:** admit TST.B/W/L (An) into traces ([500bf92](https://github.com/benletchford/m68k-rs/commit/500bf9229ab0c9a13d74260a296cb0c327c80e14))
* **jit:** const-initialize the trace-JIT thread-local ([5b791f6](https://github.com/benletchford/m68k-rs/commit/5b791f6027edfbfd072b9e28df2ce8553d065e55))
* **jit:** make structural trace rejection durable safely ([6202aec](https://github.com/benletchford/m68k-rs/commit/6202aec49b7fa2db69f4a127a0594c268fe81a24))

## [0.10.14](https://github.com/benletchford/m68k-rs/compare/m68k-v0.10.13...m68k-v0.10.14) (2026-08-14)


### Bug Fixes

* **m68000/m68010:** issue MOVEM mem-to-reg discarded read after long transfers ([#126](https://github.com/benletchford/m68k-rs/issues/126)) ([9d1fbe0](https://github.com/benletchford/m68k-rs/commit/9d1fbe0984a7f24fbb46ddf62da1034bd6925e24))

## [0.10.13](https://github.com/benletchford/m68k-rs/compare/m68k-v0.10.12...m68k-v0.10.13) (2026-08-12)


### Performance Improvements

* admit absolute-addressed TST into the memory-TST family ([#117](https://github.com/benletchford/m68k-rs/issues/117)) ([d5af2c4](https://github.com/benletchford/m68k-rs/commit/d5af2c490533abe8ab611b5ede7616e55dd9cbf3))

## [0.10.12](https://github.com/benletchford/m68k-rs/compare/m68k-v0.10.11...m68k-v0.10.12) (2026-08-12)


### Performance Improvements

* record through constant-target JSRs and make call permission durable ([0d8cdc7](https://github.com/benletchford/m68k-rs/commit/0d8cdc7c537d2669faf8024d3838dd3176d3e3e2))

## [0.10.11](https://github.com/benletchford/m68k-rs/compare/m68k-v0.10.10...m68k-v0.10.11) (2026-08-12)


### Performance Improvements

* record through BSR calls on a retry, with per-segment SMC intervals ([8cf482f](https://github.com/benletchford/m68k-rs/commit/8cf482f03b03e684f2f666d9ee1cc94094772c8f))

## [0.10.10](https://github.com/benletchford/m68k-rs/compare/m68k-v0.10.9...m68k-v0.10.10) (2026-08-11)


### Performance Improvements

* admit AND and OR from memory into the register-ALU family ([14145e6](https://github.com/benletchford/m68k-rs/commit/14145e6184d3a1b2d287e810199337e88a804db1))

## [0.10.9](https://github.com/benletchford/m68k-rs/compare/m68k-v0.10.8...m68k-v0.10.9) (2026-08-11)


### Performance Improvements

* admit absolute-addressed CLR into the memory-CLR family ([75baded](https://github.com/benletchford/m68k-rs/commit/75baded6c8c661a965d32fd0ed7a7d750bc1da76))

## [0.10.8](https://github.com/benletchford/m68k-rs/compare/m68k-v0.10.7...m68k-v0.10.8) (2026-08-11)


### Performance Improvements

* seed trace candidacy from guard exits and chain compiled continuations ([04f41a0](https://github.com/benletchford/m68k-rs/commit/04f41a0d4957e0420383175c967b9025bcd07320))

## [0.10.7](https://github.com/benletchford/m68k-rs/compare/m68k-v0.10.6...m68k-v0.10.7) (2026-08-11)


### Performance Improvements

* salvage a blocked recording's prefix through its last branch ([0c64208](https://github.com/benletchford/m68k-rs/commit/0c64208069ed0fe4b2ccbab7841a76c4253119da))

## [0.10.6](https://github.com/benletchford/m68k-rs/compare/m68k-v0.10.5...m68k-v0.10.6) (2026-08-10)


### Performance Improvements

* admit LINK/UNLK frame ops into traces ([865ebd9](https://github.com/benletchford/m68k-rs/commit/865ebd9e5b78e1c06638a6010a9304b17fbf4973))

## [0.10.5](https://github.com/benletchford/m68k-rs/compare/m68k-v0.10.4...m68k-v0.10.5) (2026-08-09)


### Performance Improvements

* JIT immediate MOVE stores to memory destinations ([40a8cac](https://github.com/benletchford/m68k-rs/commit/40a8cace840b35f4c32f72aa044849104062db35))

## [0.10.4](https://github.com/benletchford/m68k-rs/compare/m68k-v0.10.3...m68k-v0.10.4) (2026-08-09)


### Performance Improvements

* JIT CLR to predecrement destinations ([e0368a0](https://github.com/benletchford/m68k-rs/commit/e0368a0e81a668ba367479d66f459b150cdfc9eb))

## [0.10.3](https://github.com/benletchford/m68k-rs/compare/m68k-v0.10.2...m68k-v0.10.3) (2026-08-09)


### Performance Improvements

* jit stores to brief-indexed destinations (MOVE, CLR) ([6c7e8c5](https://github.com/benletchford/m68k-rs/commit/6c7e8c5743a59a7511477c46f1fbecaa0c0e5634))

## [0.10.2](https://github.com/benletchford/m68k-rs/compare/m68k-v0.10.1...m68k-v0.10.2) (2026-08-09)


### Performance Improvements

* jit register-to-memory subtracts ([8796494](https://github.com/benletchford/m68k-rs/commit/879649408f1417a5050ff8f122e59939e1f1b1be))

## [0.10.1](https://github.com/benletchford/m68k-rs/compare/m68k-v0.10.0...m68k-v0.10.1) (2026-08-09)


### Performance Improvements

* JIT register-count shifts ([662c6a1](https://github.com/benletchford/m68k-rs/commit/662c6a1df0197aa658d1afb1dbfb3f9df7d67957))

## [0.10.0](https://github.com/benletchford/m68k-rs/compare/m68k-v0.9.1...m68k-v0.10.0) (2026-08-09)


### Features

* classify pure poll loops at trace compile time ([5ecdc72](https://github.com/benletchford/m68k-rs/commit/5ecdc72a54431f7d1cf6c98d928c098b51a721fc))

## [0.9.1](https://github.com/benletchford/m68k-rs/compare/m68k-v0.9.0...m68k-v0.9.1) (2026-08-08)


### Performance Improvements

* jit immediate word multiplies ([e1eb2ae](https://github.com/benletchford/m68k-rs/commit/e1eb2aeb3ed3c30312a36ddf7251f814de1259ea))

## [0.9.0](https://github.com/benletchford/m68k-rs/compare/m68k-v0.8.3...m68k-v0.9.0) (2026-08-08)


### Features

* **trace-profile:** report silent-rejection opcodes ([ff6455f](https://github.com/benletchford/m68k-rs/commit/ff6455f95f1c14c7a8341034c169d778921545cd))


### Performance Improvements

* **execute:** decode register CLR for boundary hooks ([b1d4891](https://github.com/benletchford/m68k-rs/commit/b1d4891f586a64d56b6ca31fbabe7fc0e84d83a1))

## [0.8.3](https://github.com/benletchford/m68k-rs/compare/m68k-v0.8.2...m68k-v0.8.3) (2026-08-06)


### Performance Improvements

* **execute:** add precise decoded dispatch for boundary-hook runs ([3a2c591](https://github.com/benletchford/m68k-rs/commit/3a2c5918ba4b9eecc112eb2a50ae56c1fedbb920))

## [0.8.2](https://github.com/benletchford/m68k-rs/compare/m68k-v0.8.1...m68k-v0.8.2) (2026-08-06)


### Bug Fixes

* **trace-profile:** attribute recordings that end with no unsupported opcode ([153436b](https://github.com/benletchford/m68k-rs/commit/153436b8bb62b5281345489a904eae135de6265b))


### Performance Improvements

* JIT brief-indexed LEA ([934f5ca](https://github.com/benletchford/m68k-rs/commit/934f5ca60438c09adfb5a90bd11b78be000dc8e5))

## [0.8.1](https://github.com/benletchford/m68k-rs/compare/m68k-v0.8.0...m68k-v0.8.1) (2026-08-06)


### Performance Improvements

* JIT displacement PEA pushes ([6313f2f](https://github.com/benletchford/m68k-rs/commit/6313f2fc49187fff335ef8e47ac89da89f28a9ac))

## [0.8.0](https://github.com/benletchford/m68k-rs/compare/m68k-v0.7.2...m68k-v0.8.0) (2026-08-05)


### Features

* report exact trace recording paths ([0edf7df](https://github.com/benletchford/m68k-rs/commit/0edf7df5bb70803671fe468ddbc85fe2f3a5c921))

## [0.7.2](https://github.com/benletchford/m68k-rs/compare/m68k-v0.7.1...m68k-v0.7.2) (2026-08-05)


### Performance Improvements

* JIT indexed immediate word compares ([bfe4a2d](https://github.com/benletchford/m68k-rs/commit/bfe4a2d9839cc3dd18942552829c541cdbd0f09d))

## [0.7.1](https://github.com/benletchford/m68k-rs/compare/m68k-v0.7.0...m68k-v0.7.1) (2026-08-05)


### Performance Improvements

* JIT brief-indexed memory-source ALU operations ([0bc6b89](https://github.com/benletchford/m68k-rs/commit/0bc6b891db8b1f99b0edf806dfa12a8e64cd8e85))
* JIT fixed-point state update loops ([303f5e3](https://github.com/benletchford/m68k-rs/commit/303f5e3309fbde2dd603c5d99b3c18d60de85046))

## [0.7.0](https://github.com/benletchford/m68k-rs/compare/m68k-v0.6.0...m68k-v0.7.0) (2026-08-04)


### Features

* add exact-width memory bit-field bus accesses ([d4ad107](https://github.com/benletchford/m68k-rs/commit/d4ad10793271fecc6f0c381d7c89cc3e38449c45))
* expose interrupt-entry cycle boundaries ([04a3bb0](https://github.com/benletchford/m68k-rs/commit/04a3bb07a907d7792eb7d445fce48066c6e5a6cf))


### Performance Improvements

* continue trace recording through full dispatch ([aba25ec](https://github.com/benletchford/m68k-rs/commit/aba25ec5dd0d41705ed0cb6b46e9690a46928ac8))
* JIT packed lookup generator loops ([95c25ac](https://github.com/benletchford/m68k-rs/commit/95c25acdda9d2691769157787c5834822f29d57b))

## [0.6.0](https://github.com/benletchford/m68k-rs/compare/m68k-v0.5.3...m68k-v0.6.0) (2026-08-04)


### Features

* add instruction-boundary cycle hooks ([#62](https://github.com/benletchford/m68k-rs/issues/62)) ([af37111](https://github.com/benletchford/m68k-rs/commit/af3711149ad2b4c1cd49511d09a6e98bd48bc758))

## [0.5.3](https://github.com/benletchford/m68k-rs/compare/m68k-v0.5.2...m68k-v0.5.3) (2026-08-04)


### Performance Improvements

* JIT guarded indexed scans ([72f69e2](https://github.com/benletchford/m68k-rs/commit/72f69e2857346c5536f394d4b447c0ac8775fac3))

## [0.5.2](https://github.com/benletchford/m68k-rs/compare/m68k-v0.5.1...m68k-v0.5.2) (2026-08-02)


### Bug Fixes

* honor bus boundaries after interrupt entry ([1e7124b](https://github.com/benletchford/m68k-rs/commit/1e7124ba3c9dfa7b6ad272e4d8dd03664f77f1ad))

## [0.5.1](https://github.com/benletchford/m68k-rs/compare/m68k-v0.5.0...m68k-v0.5.1) (2026-08-02)


### Bug Fixes

* remove 020 result forwarding and make the DBcc refill alignment dependent ([ebe891f](https://github.com/benletchford/m68k-rs/commit/ebe891f0e808c693f18ed97b75edb9105f7a32f2))

## [0.5.0](https://github.com/benletchford/m68k-rs/compare/m68k-v0.4.0...m68k-v0.5.0) (2026-08-02)


### Features

* calibrate 020 taken-branch refill and model result forwarding from real hardware ([0b9117a](https://github.com/benletchford/m68k-rs/commit/0b9117a83217a61fc3096bbf4860d59bd0fdf8d5))

## [0.4.0](https://github.com/benletchford/m68k-rs/compare/m68k-v0.3.2...m68k-v0.4.0) (2026-08-01)


### Features

* add bus-requested cycle boundaries ([#48](https://github.com/benletchford/m68k-rs/issues/48)) ([70ead97](https://github.com/benletchford/m68k-rs/commit/70ead97e05c22fcfe5101c7567e9fe1ebb88b412))

## [0.3.2](https://github.com/benletchford/m68k-rs/compare/m68k-v0.3.1...m68k-v0.3.2) (2026-07-31)


### Bug Fixes

* correct public API documentation ([e0d0b57](https://github.com/benletchford/m68k-rs/commit/e0d0b57fe5f0007a87d0e4027f29039bd5105cc5))

## [0.3.1](https://github.com/benletchford/m68k-rs/compare/m68k-v0.3.0...m68k-v0.3.1) (2026-07-31)


### Bug Fixes

* make native JIT dependencies opt in ([39e767a](https://github.com/benletchford/m68k-rs/commit/39e767a00b6365880a71e44f0805c97aae7f9a02))

## [0.3.0](https://github.com/benletchford/m68k-rs/compare/m68k-v0.2.5...m68k-v0.3.0) (2026-07-31)


### Features

* unify cycle-exact and high-performance emulation ([8d11edf](https://github.com/benletchford/m68k-rs/commit/8d11edf75feb62dd3211bfda7a3cb9a781f6b3e6))

## [0.2.5](https://github.com/benletchford/m68k-rs/compare/m68k-v0.2.4...m68k-v0.2.5) (2026-07-25)


### Performance Improvements

* batch profitable self-loops in native JIT ([36922d8](https://github.com/benletchford/m68k-rs/commit/36922d8a0f892353be9572c3f7c12173c68a854a))
* JIT brief-indexed MOVE and postincrement ADD loops ([db116c2](https://github.com/benletchford/m68k-rs/commit/db116c2fbba94c06a6bdf0ab98742d63e914bef0))
* JIT data-only MOVEM.W postincrement loops ([00f635f](https://github.com/benletchford/m68k-rs/commit/00f635f2c93cafec0567956423bc7bc0a90548f1))
* JIT immediate ASR and LSL shifts ([0897f04](https://github.com/benletchford/m68k-rs/commit/0897f045c38a77ddb30bcbd1309bc773fa499c84))
* JIT memory-source ADD and SUB traces ([99c0f19](https://github.com/benletchford/m68k-rs/commit/99c0f19383506b994db67d779214bfcac16b226e))
* JIT profitable indirect JSR boundaries ([abad647](https://github.com/benletchford/m68k-rs/commit/abad647e23814c07f22824ec556797dd97b621a2))

## [0.2.4](https://github.com/benletchford/m68k-rs/compare/m68k-v0.2.3...m68k-v0.2.4) (2026-07-24)


### Bug Fixes

* count successful calls in trace adaptation ([a2dcfbd](https://github.com/benletchford/m68k-rs/commit/a2dcfbd5c107a0bf09ffbf6c24d289d19e624f88))


### Performance Improvements

* adapt JIT traces to dominant branch paths ([4b95efb](https://github.com/benletchford/m68k-rs/commit/4b95efb1317ba2cccc763426ac64690a67d1489a))

## [0.2.3](https://github.com/benletchford/m68k-rs/compare/m68k-v0.2.2...m68k-v0.2.3) (2026-07-24)


### Performance Improvements

* JIT hot memory-source CMP loops ([3571e27](https://github.com/benletchford/m68k-rs/commit/3571e2754399bc5ef229f97687fac585a911df16))
* JIT hot memory-source CMP loops ([a497005](https://github.com/benletchford/m68k-rs/commit/a49700513c4c2e789c103eb8642e6368e2c83a93))
* JIT two-instruction self-loops ([6433e09](https://github.com/benletchford/m68k-rs/commit/6433e094a82fc8bf7db23c214e60ab152200105d))
* JIT two-instruction self-loops ([cdc342a](https://github.com/benletchford/m68k-rs/commit/cdc342a3f82eab52308a31407678c508af6477db))

## [0.2.2](https://github.com/benletchford/m68k-rs/compare/m68k-v0.2.1...m68k-v0.2.2) (2026-07-23)


### Performance Improvements

* extend traces for Classic Mac memory loops ([a714fc0](https://github.com/benletchford/m68k-rs/commit/a714fc02f71d5747cf84b974e334476be643deb4))
* extend traces for Classic Mac memory loops ([b30fe3b](https://github.com/benletchford/m68k-rs/commit/b30fe3b4b95ff1281cc4ebd67634303b8f01b92a))
* fast-path classic Mac displacement memory ops ([6e8e018](https://github.com/benletchford/m68k-rs/commit/6e8e018e7cfd485a04566d1927bb289cf73a01ae))
* fast-path classic Mac displacement memory ops ([287cd02](https://github.com/benletchford/m68k-rs/commit/287cd024b05ab0a50ae96e7c42fec11b48b4e8df))
* inline generic memory helpers ([146c350](https://github.com/benletchford/m68k-rs/commit/146c350b62c7a7d33d9332625a6bb837f55585d3))
* inline generic memory helpers ([128a6a2](https://github.com/benletchford/m68k-rs/commit/128a6a218a9880fc6f3ed03ad860ea5804063505))
* inline memory operation internals ([e782cff](https://github.com/benletchford/m68k-rs/commit/e782cffeb365b3ca9bb5a7a806429a36735bbac6))
* inline memory operation internals ([a90d60a](https://github.com/benletchford/m68k-rs/commit/a90d60a82998b7a17e434356234301b26418f325))
* inline the decoded simple-op executor ([9a808c5](https://github.com/benletchford/m68k-rs/commit/9a808c5cdac218ea1008cd0017dc226ddc28fccc))
* inline the decoded simple-op executor ([af33e5b](https://github.com/benletchford/m68k-rs/commit/af33e5b18e268f69f3449e4a2415014b0564bf3c))
* record multi-block JIT regions ([6dfea1e](https://github.com/benletchford/m68k-rs/commit/6dfea1e86385d1e1e0cc594f688809bb9139b7a6))
* record multi-block JIT regions ([7fa51ad](https://github.com/benletchford/m68k-rs/commit/7fa51adfd44f69d5118a751d2656b379b1b268a1))

## [0.2.1](https://github.com/benletchford/m68k-rs/compare/m68k-v0.2.0...m68k-v0.2.1) (2026-07-16)


### Bug Fixes

* release-please ([609e8d3](https://github.com/benletchford/m68k-rs/commit/609e8d385b7dc5a69e7a244ff225029da511b491))
* unused mut ([7f28225](https://github.com/benletchford/m68k-rs/commit/7f282250ed0379d2b67a20229fa6867d92c16508))
