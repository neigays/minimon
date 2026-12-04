-- 已结束账期的流量存档（原始 rx/tx 字节；计费口径在展示时按节点当前设置折算）
CREATE TABLE traffic_periods (
    node_id INTEGER NOT NULL,
    start_ms INTEGER NOT NULL,
    end_ms INTEGER NOT NULL,
    rx INTEGER NOT NULL,
    tx INTEGER NOT NULL,
    PRIMARY KEY (node_id, start_ms)
) WITHOUT ROWID;
