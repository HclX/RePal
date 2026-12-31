# Chapter & Bug-Verification Demo Saves

50 sequential `--obs fair` playthrough saves spanning the entire game (New Game → Water Demon finale), grouped by chapter for quick chapter jumping, gameplay testing, and bug verification.

- **In-Game (Desktop & Web)**: Open **Load Game** and switch to the **Demo Saves (`章节演示`)** tab (`Tab` / `Q` / `E` or click the tab).
- **CLI (Desktop)**:

```bash
./repal --save saves/ch1_yuhang_xianlingdao/sc01_inn_lv1.json
# Or when running from the repository root:
cargo run --release --bin repal --features audio -- --save test_data/saves/ch1_yuhang_xianlingdao/sc01_inn_lv1.json
```

## Demo Saves Index

| # | Chapter | File | Scene | Label |
| --- | --- | --- | --- | --- |
| 1 | `ch1_yuhang_xianlingdao` | `ch1_yuhang_xianlingdao/sc01_inn_lv1.json` | `sc1` | 余杭客栈 Lv.1 |
| 2 | `ch1_yuhang_xianlingdao` | `ch1_yuhang_xianlingdao/sc04_village_lv1.json` | `sc4` | 盛渔村 Lv.1 |
| 3 | `ch1_yuhang_xianlingdao` | `ch1_yuhang_xianlingdao/sc05_dock_lv1.json` | `sc5` | 盛渔村码头 Lv.1 |
| 4 | `ch1_yuhang_xianlingdao` | `ch1_yuhang_xianlingdao/sc15_fairy_pier_lv1.json` | `sc15` | 仙灵岛渡口 Lv.1 |
| 5 | `ch1_yuhang_xianlingdao` | `ch1_yuhang_xianlingdao/sc17_fairy_lotus_lv1.json` | `sc17` | 荷花池迷阵 Lv.1 |
| 6 | `ch1_yuhang_xianlingdao` | `ch1_yuhang_xianlingdao/sc20_shuiyue_hall_lv1.json` | `sc20` | 水月宫内殿 Lv.1 |
| 7 | `ch1_yuhang_xianlingdao` | `ch1_yuhang_xianlingdao/sc06_shilipo_lv1.json` | `sc6` | 十里坡 Lv.1 |
| 8 | `ch1_yuhang_xianlingdao` | `ch1_yuhang_xianlingdao/sc11_temple_lv2.json` | `sc11` | 山神庙 Lv.2 |
| 9 | `ch2_suzhou_yinlongku` | `ch2_suzhou_yinlongku/sc22_suzhou_pier_lv4.json` | `sc22` | 苏州码头 Lv.4 |
| 10 | `ch2_suzhou_yinlongku` | `ch2_suzhou_yinlongku/sc23_suzhou_lv5.json` | `sc23` | 苏州城 Lv.5 |
| 11 | `ch2_suzhou_yinlongku` | `ch2_suzhou_yinlongku/sc25_suzhou_inn_lv5.json` | `sc25` | 苏州客栈 Lv.5 |
| 12 | `ch2_suzhou_yinlongku` | `ch2_suzhou_yinlongku/sc32_lin_courtyard_lv5.json` | `sc32` | 林家堡前院 Lv.5 |
| 13 | `ch2_suzhou_yinlongku` | `ch2_suzhou_yinlongku/sc34_lin_main_hall_lv6.json` | `sc34` | 林家堡正厅 Lv.6 |
| 14 | `ch2_suzhou_yinlongku` | `ch2_suzhou_yinlongku/sc39_suzhou_west_lv6.json` | `sc39` | 苏州西郊 Lv.6 |
| 15 | `ch2_suzhou_yinlongku` | `ch2_suzhou_yinlongku/sc42_yinlong_forest_lv6.json` | `sc42` | 隐龙窟外林 Lv.6 |
| 16 | `ch2_suzhou_yinlongku` | `ch2_suzhou_yinlongku/sc44_yinlong_entry_lv6.json` | `sc44` | 隐龙窟入口 Lv.6 |
| 17 | `ch2_suzhou_yinlongku` | `ch2_suzhou_yinlongku/sc47_yinlong_boss_lv9.json` | `sc47` | 隐龙窟密室 Lv.9 |
| 18 | `ch3_baihe_guiyin` | `ch3_baihe_guiyin/sc49_baihe_village_lv9.json` | `sc49` | 白河村 Lv.9 |
| 19 | `ch3_baihe_guiyin` | `ch3_baihe_guiyin/sc60_tomb_f1_lv11.json` | `sc60` | 将军冢一层 Lv.11 |
| 20 | `ch3_baihe_guiyin` | `ch3_baihe_guiyin/sc59_blood_pool_lv13.json` | `sc59` | 血池 Lv.13 |
| 21 | `ch3_baihe_guiyin` | `ch3_baihe_guiyin/sc55_guiyin_mountain_lv15.json` | `sc55` | 鬼阴山 Lv.15 |
| 22 | `ch3_baihe_guiyin` | `ch3_baihe_guiyin/sc67_guiyin_altar_lv16.json` | `sc67` | 鬼阴坛 Lv.16 |
| 23 | `ch4_yangzhou_toad_cave` | `ch4_yangzhou_toad_cave/sc80_yangzhou_road_lv16.json` | `sc80` | 扬州郊道 Lv.16 |
| 24 | `ch4_yangzhou_toad_cave` | `ch4_yangzhou_toad_cave/sc82_yangzhou_south_lv16.json` | `sc82` | 扬州南街 Lv.16 |
| 25 | `ch4_yangzhou_toad_cave` | `ch4_yangzhou_toad_cave/sc92_well_secret_lv17.json` | `sc92` | 扬州枯井 Lv.17 |
| 26 | `ch4_yangzhou_toad_cave` | `ch4_yangzhou_toad_cave/sc84_yangzhou_north_lv17.json` | `sc84` | 扬州北街 Lv.17 |
| 27 | `ch4_yangzhou_toad_cave` | `ch4_yangzhou_toad_cave/sc105_north_bridge_lv17.json` | `sc105` | 扬州北桥 Lv.17 |
| 28 | `ch4_yangzhou_toad_cave` | `ch4_yangzhou_toad_cave/sc103_toad_cave_lv18.json` | `sc103` | 蛤蟆谷山洞 Lv.18 |
| 29 | `ch4_yangzhou_toad_cave` | `ch4_yangzhou_toad_cave/sc106_wild_inn_lv19.json` | `sc106` | 野店外 Lv.19 |
| 30 | `ch5_capital_shushan_tower` | `ch5_capital_shushan_tower/sc112_capital_dock_lv19.json` | `sc112` | 京城码头 Lv.19 |
| 31 | `ch5_capital_shushan_tower` | `ch5_capital_shushan_tower/sc125_minister_manor_lv19.json` | `sc125` | 尚书府寝室 Lv.19 |
| 32 | `ch5_capital_shushan_tower` | `ch5_capital_shushan_tower/sc155_shushan_gate_lv19.json` | `sc155` | 蜀山山门 Lv.19 |
| 33 | `ch5_capital_shushan_tower` | `ch5_capital_shushan_tower/sc159_shushan_hall_lv19.json` | `sc159` | 蜀山大殿 Lv.19 |
| 34 | `ch5_capital_shushan_tower` | `ch5_capital_shushan_tower/sc146_tower_entry_lv19.json` | `sc146` | 锁妖塔入口 Lv.19 |
| 35 | `ch5_capital_shushan_tower` | `ch5_capital_shushan_tower/sc147_tower_f3_lv20.json` | `sc147` | 锁妖塔三层 Lv.20 |
| 36 | `ch5_capital_shushan_tower` | `ch5_capital_shushan_tower/sc148_tower_f5_lv21.json` | `sc148` | 锁妖塔五层 Lv.21 |
| 37 | `ch5_capital_shushan_tower` | `ch5_capital_shushan_tower/sc154_tower_f6_lv22.json` | `sc154` | 锁妖塔六层 Lv.22 |
| 38 | `ch5_capital_shushan_tower` | `ch5_capital_shushan_tower/sc156_tower_f7_lv24.json` | `sc156` | 锁妖塔七层 Lv.24 |
| 39 | `ch5_capital_shushan_tower` | `ch5_capital_shushan_tower/sc168_tower_f8_lv25.json` | `sc168` | 锁妖塔八层 Lv.25 |
| 40 | `ch5_capital_shushan_tower` | `ch5_capital_shushan_tower/sc152_demon_pool_lv26.json` | `sc152` | 化妖池战后 Lv.26 |
| 41 | `ch6_miao_dali_past` | `ch6_miao_dali_past/sc174_shenggu_lv28.json` | `sc174` | 圣姑家 Lv.28 |
| 42 | `ch6_miao_dali_past` | `ch6_miao_dali_past/sc202_dali_lv30.json` | `sc202` | 大理城 Lv.30 |
| 43 | `ch6_miao_dali_past` | `ch6_miao_dali_past/sc227_past_nanzhao_lv32.json` | `sc227` | 十年前南诏 Lv.32 |
| 44 | `ch6_miao_dali_past` | `ch6_miao_dali_past/sc231_past_waterway_lv32.json` | `sc231` | 十年前水道 Lv.32 |
| 45 | `ch6_miao_dali_past` | `ch6_miao_dali_past/sc203_nuwa_temple_lv33.json` | `sc203` | 女娲神殿 Lv.33 |
| 46 | `ch6_miao_dali_past` | `ch6_miao_dali_past/sc174_shenggu_woke_up_lv34.json` | `sc174` | 圣姑家苏醒 Lv.34 |
| 47 | `ch7_nanzhao_finale` | `ch7_nanzhao_finale/sc291_undersea_1_lv35.json` | `sc291` | 海底通道一 Lv.35 |
| 48 | `ch7_nanzhao_finale` | `ch7_nanzhao_finale/sc279_undersea_hub_lv37.json` | `sc279` | 海底迷宫枢纽 Lv.37 |
| 49 | `ch7_nanzhao_finale` | `ch7_nanzhao_finale/sc278_moon_lord_lv50.json` | `sc278` | 南诏正殿终章 Lv.50 |
| 50 | `ch7_nanzhao_finale` | `ch7_nanzhao_finale/sc281_water_demon_lv51.json` | `sc281` | 水魔兽决战 Lv.51 |
