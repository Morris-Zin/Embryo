-- Disposable MariaDB probe for fresh plans with shared locks on every Item.
-- Install before restoring the benchmark run state and never in a voucher.
DELIMITER //
CREATE PROCEDURE khitmee_probe_ordered_stock_locks(IN plan JSON)
READS SQL DATA
SQL SECURITY INVOKER
BEGIN
    DECLARE done BOOLEAN DEFAULT FALSE;
    DECLARE found_row BOOLEAN;
    DECLARE code VARCHAR(140);
    DECLARE warehouse_name VARCHAR(140);
    DECLARE expected_method VARCHAR(140);
    DECLARE locked_name VARCHAR(140);
    DECLARE locked_code VARCHAR(140);
    DECLARE locked_warehouse VARCHAR(140);
    DECLARE stock_flag INT;
    DECLARE serial_flag INT;
    DECLARE batch_flag INT;
    DECLARE negative_flag INT;
    DECLARE method VARCHAR(140);
    DECLARE item_rows JSON DEFAULT JSON_ARRAY();
    DECLARE bin_rows JSON DEFAULT JSON_ARRAY();
    DECLARE items CURSOR FOR
        SELECT item_code, valuation_method
        FROM JSON_TABLE(plan, '$.items[*]' COLUMNS (
            ord FOR ORDINALITY,
            item_code VARCHAR(140) PATH '$[0]' ERROR ON ERROR,
            valuation_method VARCHAR(140) PATH '$[1]' ERROR ON ERROR
        )) requested
        ORDER BY ord;
    DECLARE bins CURSOR FOR
        SELECT item_code, warehouse
        FROM JSON_TABLE(plan, '$.pairs[*]' COLUMNS (
            ord FOR ORDINALITY,
            item_code VARCHAR(140) PATH '$[0]' ERROR ON ERROR,
            warehouse VARCHAR(140) PATH '$[1]' ERROR ON ERROR
        )) requested
        ORDER BY ord;
    DECLARE CONTINUE HANDLER FOR NOT FOUND SET done = TRUE;

    IF @@autocommit <> 0 THEN
        SIGNAL SQLSTATE '45000' SET MESSAGE_TEXT = 'Stock locks require autocommit off';
    END IF;

    OPEN items;
    item_loop: LOOP
        FETCH items INTO code, expected_method;
        IF done THEN LEAVE item_loop; END IF;

        BEGIN
            DECLARE CONTINUE HANDLER FOR NOT FOUND SET found_row = FALSE;
            SET found_row = TRUE;
            SELECT item.name, item.is_stock_item, item.has_serial_no, item.has_batch_no,
                   item.allow_negative_stock, item.valuation_method
            INTO locked_name, stock_flag, serial_flag, batch_flag, negative_flag, method
            FROM `tabItem` AS item WHERE item.name = code LOCK IN SHARE MODE;
        END;
        IF NOT found_row THEN
            SET item_rows = JSON_ARRAY_APPEND(item_rows, '$', JSON_ARRAY());
            LEAVE item_loop;
        END IF;
        SET item_rows = JSON_ARRAY_APPEND(item_rows, '$',
            JSON_ARRAY(locked_name, stock_flag, serial_flag, batch_flag, negative_flag, method));
        IF NOT COALESCE(stock_flag, 0) OR COALESCE(serial_flag, 0) OR COALESCE(batch_flag, 0)
            OR COALESCE(negative_flag, 0) OR NOT (BINARY method <=> BINARY expected_method) THEN
            LEAVE item_loop;
        END IF;
    END LOOP;
    CLOSE items;

    -- A cursor only reports exhaustion after its final successful fetch.
    IF done THEN
        SET done = FALSE;
        OPEN bins;
        bin_loop: LOOP
            FETCH bins INTO code, warehouse_name;
            IF done THEN LEAVE bin_loop; END IF;

            BEGIN
                DECLARE CONTINUE HANDLER FOR NOT FOUND SET found_row = FALSE;
                SET found_row = TRUE;
                SELECT name, item_code, warehouse INTO locked_name, locked_code, locked_warehouse
                FROM `tabBin` FORCE INDEX (`unique_item_warehouse`)
                WHERE item_code = code AND warehouse = warehouse_name FOR UPDATE;
            END;
            IF NOT found_row THEN
                SET bin_rows = JSON_ARRAY_APPEND(bin_rows, '$', JSON_ARRAY());
                LEAVE bin_loop;
            END IF;
            SET bin_rows = JSON_ARRAY_APPEND(bin_rows, '$',
                JSON_ARRAY(locked_name, locked_code, locked_warehouse));
        END LOOP;
        CLOSE bins;
    END IF;

    SELECT item_rows, bin_rows;
END//
DELIMITER ;
