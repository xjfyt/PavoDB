:begin
CREATE NODE TABLE Paper(id INT64, name STRING, PRIMARY KEY(id))
CREATE NODE TABLE Topic(id INT64, name STRING, PRIMARY KEY(id))
CREATE REL TABLE Mentions(FROM Paper TO Topic, evidence STRING)
CREATE REL TABLE Cites(FROM Paper TO Paper)
CREATE (:Paper {id:1,name:'城市树木调查'}), (:Paper {id:2,name:'夏季气温记录'}), (:Paper {id:3,name:'社区公园观察'})
CREATE (:Topic {id:10,name:'城市热岛'}), (:Topic {id:11,name:'树冠覆盖'}), (:Topic {id:12,name:'步行舒适度'})
MATCH (p:Paper {id:1}), (a:Topic {id:10}), (b:Topic {id:11}) CREATE (p)-[:Mentions {evidence:'第 2 页'}]->(a), (p)-[:Mentions {evidence:'图 1'}]->(b)
MATCH (p:Paper {id:2}), (a:Topic {id:10}) CREATE (p)-[:Mentions {evidence:'表 2'}]->(a)
MATCH (p:Paper {id:3}), (a:Topic {id:12}), (b:Topic {id:11}) CREATE (p)-[:Mentions {evidence:'附录 A'}]->(a), (p)-[:Mentions {evidence:'第 6 页'}]->(b)
MATCH (a:Paper {id:1}), (b:Paper {id:2}), (c:Paper {id:3}) CREATE (a)-[:Cites]->(b), (c)-[:Cites]->(a)
:commit
MATCH (p:Paper)-[r:Mentions]->(t:Topic {name:'树冠覆盖'}) RETURN p.name, r.evidence ORDER BY p.id
