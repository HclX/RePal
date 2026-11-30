# Chapter & Bug-Verification Saves (`Slot 78`–`Slot 100`)

Preset `.json` saves grouped by chapter for quick chapter jumping, gameplay testing, and bug verification.

- **In-Game (Desktop & Web)**: Open **Load Game** and page right (`→`) to **Slots 78–100** (Pages 16–20). Any slot without a local player save automatically shows the preset chapter save below; saving to a slot overrides it with your own save.
- **CLI (Desktop)**:

```bash
./repal --save saves/ch1_yuhang_xianlingdao/sc01_inn_lv1.json
# Or when running from the repository root:
cargo run --release --bin repal --features audio -- --save test_data/saves/ch1_yuhang_xianlingdao/sc01_inn_lv1.json
```

## Presets Index

| Slot | Chapter | File | Scene | Label |
| --- | --- | --- | --- | --- |
| 78 | `ch1_yuhang_xianlingdao` | `ch1_yuhang_xianlingdao/sc01_inn_lv1.json` | `sc1` | 余杭客栈 Lv.1 |
| 79 | `ch1_yuhang_xianlingdao` | `ch1_yuhang_xianlingdao/sc05_dock_lv1.json` | `sc5` | 盛渔村码头 Lv.1 |
| 80 | `ch1_yuhang_xianlingdao` | `ch1_yuhang_xianlingdao/sc15_fairy_island_lv1.json` | `sc15` | 仙灵岛渡口 Lv.1 |
| 81 | `ch2_linjiabao_yinlongku` | `ch2_linjiabao_yinlongku/sc35_lin_manor_lv6.json` | `sc35` | 林家堡内院 Lv.6 |
| 82 | `ch2_linjiabao_yinlongku` | `ch2_linjiabao_yinlongku/sc42_yinlong_forest_lv6.json` | `sc42` | 隐龙窟山林 Lv.6 |
| 83 | `ch2_linjiabao_yinlongku` | `ch2_linjiabao_yinlongku/sc44_yinlong_gate_lv6.json` | `sc44` | 隐龙窟洞口 Lv.6 |
| 84 | `ch2_linjiabao_yinlongku` | `ch2_linjiabao_yinlongku/sc45_yinlong_west_lv8.json` | `sc45` | 隐龙窟西廊 Lv.8 |
| 85 | `ch2_linjiabao_yinlongku` | `ch2_linjiabao_yinlongku/sc40_yinlong_east_lv10.json` | `sc40` | 隐龙窟东廊 Lv.10 |
| 86 | `ch2_linjiabao_yinlongku` | `ch2_linjiabao_yinlongku/sc46_yinlong_hall_lv12.json` | `sc46` | 隐龙窟大厅 Lv.12 |
| 87 | `ch2_linjiabao_yinlongku` | `ch2_linjiabao_yinlongku/sc47_yinlong_boss_lv14.json` | `sc47` | 隐龙窟密室 Lv.14 |
| 88 | `ch3_baihe_heishui` | `ch3_baihe_heishui/sc48_baihe_path_lv14.json` | `sc48` | 白河村小道 Lv.14 |
| 89 | `ch3_baihe_heishui` | `ch3_baihe_heishui/sc53_han_clinic_lv14.json` | `sc53` | 韩医仙内堂 Lv.14 |
| 90 | `ch3_baihe_heishui` | `ch3_baihe_heishui/sc49_baihe_village_lv14.json` | `sc49` | 白河村 Lv.14 |
| 91 | `ch3_baihe_heishui` | `ch3_baihe_heishui/sc54_baihe_crossroad_lv14.json` | `sc54` | 白河岔路口 Lv.14 |
| 92 | `ch3_baihe_heishui` | `ch3_baihe_heishui/sc61_heishui_town_lv14.json` | `sc61` | 黑水镇 Lv.14 |
| 93 | `ch4_generals_tomb_blood_pool` | `ch4_generals_tomb_blood_pool/sc60_tomb_f1_lv15.json` | `sc60` | 将军冢一层 Lv.15 |
| 94 | `ch4_generals_tomb_blood_pool` | `ch4_generals_tomb_blood_pool/sc60_tomb_f1_lv18.json` | `sc60` | 将军冢一层 Lv.18 |
| 95 | `ch4_generals_tomb_blood_pool` | `ch4_generals_tomb_blood_pool/sc65_tomb_f2_lv15.json` | `sc65` | 将军冢二层 Lv.15 |
| 96 | `ch4_generals_tomb_blood_pool` | `ch4_generals_tomb_blood_pool/sc65_tomb_f2_lv21.json` | `sc65` | 将军冢二层 Lv.21 |
| 97 | `ch4_generals_tomb_blood_pool` | `ch4_generals_tomb_blood_pool/sc59_blood_pool_entry_lv21.json` | `sc59` | 血池入口 Lv.21 |
| 98 | `ch4_generals_tomb_blood_pool` | `ch4_generals_tomb_blood_pool/sc59_blood_pool_boss_lv30.json` | `sc59` | 血池首领前 Lv.30 |
| 99 | `ch4_generals_tomb_blood_pool` | `ch4_generals_tomb_blood_pool/sc59_blood_pool_post_boss_lv30.json` | `sc59` | 血池首领后 Lv.30 |
| 100 | `ch4_generals_tomb_blood_pool` | `ch4_generals_tomb_blood_pool/sc64_outside_tomb_lv30.json` | `sc64` | 乱葬岗外 Lv.30 |
