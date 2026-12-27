# 连通性、社区发现与链接预测

> **对应代码** — [连通性与局部结构](../../crates/pavodb-analytics/src/communities.rs) · [加权社区划分](../../crates/pavodb-analytics/src/communities/partition.rs) · [回归用例](../../crates/pavodb-analytics/src/communities/tests.rs)
> **维护提示** — 变更权重、方向、平局处理、迭代上限或列名时更新
> **最后验证** — 2026-12-27

## 一、按任务选择

所有过程在当前图投影上只读运行。可用 `nodeLabels`、`edgeLabels` 控制分析范围。节点与分量结果按物理节点 ID 升序排列，孤立点保留。分量或社区的代表值是其中最小的物理节点 ID，重新导入后可能改变。跨库存储分析结果时应同时保存业务主键、投影条件与图版本。

| 过程 | 适用场景 | 输出 |
|---|---|---|
| `algo.wcc` | 检查知识库断开的部分，忽略方向 | nodeId、componentId、size |
| `algo.scc` | 查找可互相到达的节点。默认有向，`directed=false` 时等价于弱连通分量 | nodeId、componentId、size |
| `algo.label_propagation` | 快速获取候选主题分组 | nodeId、communityId、size、iterations、converged |
| `algo.louvain` | 按模块度多层聚合，提供 GraphRAG 文档分组 | nodeId、communityId、size、modularity、levels、iterations、converged |
| `algo.triangles` 或 `algo.clustering` | 查看每个节点参与的三角形数量与局部聚类系数 | nodeId、triangles、coefficient |
| `algo.kcore` | 识别互相支持的密集子图 | nodeId、core |
| `algo.jaccard` | 对比两个节点的邻居重叠程度 | source、target、jaccard |
| `algo.link_prediction` | 核对一对实体的结构关联证据 | Jaccard 三列及下文四种指标 |
| `algo.recommend_links` | 从两跳邻居中筛选尚无直接关系的候选实体 | 与链接预测相同 |

## 二、加权社区与局部结构

两种社区算法均按无向图计算，按内部 ID 顺序确定性迭代。默认每条关系权重为 1。可选 `weight` 指定非负数值属性，同一对端点的平行边和反向边累加，零权重不计。每条自环对 Louvain 度数贡献两倍权重，标签传播忽略自投票。其余过程拒绝 `weight`。

- 标签传播在同一轮内即时更新，最高票并列先保留原标签，否则取最小候选标签。Louvain 按节点尝试迁移到相邻社区或独立成组。每层收敛后将社区收缩为下一层节点，最终映射回原图。两种方法都不能保证全局最优。
- `maxIterations` 默认 50，范围 1–1000，控制每层的扫描轮数。Louvain 的 `maxLevels` 默认 10，范围 1–64。`resolution` 默认 1，必须大于 0 且不超过 1000000，增大时提高大社区的惩罚。模块度按全图计算，零总权重时取 0。每行的轮数和收敛状态对应整个投影，达到上限仍未确认稳定会标记 `converged=false`。
- 三角形、核分解和链接评分在无向简单图上执行。它们去除自环、合并平行边与反向边。节点度数为 d，参与三角形数为 t，局部聚类系数为 2t/(d(d−1))，度数小于 2 时取 0。选取 `core >= k` 的节点即可得到 k 核。

[知识检索](12-knowledge-search.md)在每个图内按词项排序，用从 0 开始的编号直接构造权重矩阵。每条输入边的权重为 1，反向边、平行边和自环仍按上述规则累加。该内部入口与 `algo.louvain` 共用[矩阵归一化和多层迭代](../../crates/pavodb-analytics/src/communities/partition.rs)，只返回最小成员编号和收敛标记。它沿用完整投影与七列结果的预算。图上的通用过程和选项保持不变。

[差分测试](../../crates/pavodb-analytics/src/communities/tests.rs)在相同编号下核对分组、收敛和限额。[主键投影测试](../../crates/pavodb/tests/louvain_keys.rs)另与临时建表及分批装载的结果、步数和字节对照。

## 三、链接评分与使用示例

成对评分需要两个不同的投影内节点 ID `source` 与 `target`。Jaccard 为邻居交集大小除以并集大小，空并集时取 0。其余指标分别是共同邻居数 `commonNeighbors`、各共同邻居度数自然对数的倒数之和 `adamicAdar`、度数倒数之和 `resourceAllocation`、两端度数乘积 `preferentialAttachment`。

推荐只需 `source`，可选 `limit` 默认 10，范围 1–1000。按 Adamic-Adar 分数降序、目标 ID 升序返回。评分是供人工或检索系统复查的线索，不会创建关系或判断事实真假。

逐条执行以下语句。第一条从示例文章图取得物理 ID，最后一条要求调用者将返回的 ID 放入绑定参数。

```cypher
MATCH (p:Paper {id:1}) RETURN id(p) AS source
CALL algo.wcc() RETURN *
CALL algo.louvain() RETURN *
CALL algo.recommend_links($options) RETURN *
```

假设第一条返回 1，可传入以下查询参数。只在 Mentions 关系上计算时，两篇共享主题的文章会形成两跳候选。

```json
{"options":{"edgeLabels":["Mentions"],"source":1,"limit":5}}
```

## 四、成本与失败边界

各过程在内存构造投影，局部评分还需建立去重邻接表。高出度节点会增加三角形与两跳候选枚举量，`limit` 只限制推荐输出行数。建议先限定节点、关系类型。无效选项、ID 或数值范围会报错。耗尽预算或取消会终止整个调用，不返回部分结果。集中回归入口为 `cargo test --locked -p pavodb-analytics communities`。
