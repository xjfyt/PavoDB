# AtlasGraph

> **维护提示** — 前端返回结构、部署方式或受测版本变化时更新
> **最后验证** — 2026-12-19

## 一、接口基线

[AtlasGraph 0.2.1](https://github.com/xjfyt/AtlasGraph/tree/692aca31b7f73abb2c582a8e3ff23aec2c76b6e5) 使用 React、Zustand 和 Cytoscape.js，桌面通过 Tauri，Web 使用同源 HTTP。该版 Web 客户端固定选择 Neo4j。桌面锁定的 Rust 包为 lbug 0.16.1 和 kuzu 0.11.3，需分别核对真实链接的原生库。

## 二、验证范围

在独立副本中，前端 23 项测试和 Web 15 项通过，跳过 1 项真实 Neo4j 集成测试。普通 Web 构建接团队示例 HTTP 数据，在 1360、390 像素宽度完成分类、分享恢复、详情、邻居、统计与搜索。只验证界面可复用。M1 的[独立浏览器](../../../prototypes/hosts/README.md)已接真实 PavoDB 快照，另在支持 PavoDB 的 AtlasGraph 本地工作区完成[只读联调](../../11-hosts/00-overview.md)，未验证容器。
