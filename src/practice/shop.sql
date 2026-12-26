-- A small shop. Every run gives the same rows.
BEGIN;

CREATE TABLE customers (
    id INTEGER PRIMARY KEY,
    name TEXT NOT NULL,
    email TEXT NOT NULL UNIQUE,
    city TEXT NOT NULL,
    joined_on TEXT NOT NULL
);

CREATE TABLE products (
    id INTEGER PRIMARY KEY,
    name TEXT NOT NULL UNIQUE,
    category TEXT NOT NULL,
    price_cents INTEGER NOT NULL CHECK (price_cents > 0),
    stock INTEGER NOT NULL DEFAULT 0
);

CREATE TABLE orders (
    id INTEGER PRIMARY KEY,
    customer_id INTEGER NOT NULL REFERENCES customers (id),
    status TEXT NOT NULL CHECK (status IN ('new', 'paid', 'sent', 'returned')),
    ordered_at TEXT NOT NULL
);

CREATE TABLE order_lines (
    order_id INTEGER NOT NULL REFERENCES orders (id) ON DELETE CASCADE,
    line INTEGER NOT NULL,
    product_id INTEGER NOT NULL REFERENCES products (id),
    quantity INTEGER NOT NULL CHECK (quantity > 0),
    price_cents INTEGER NOT NULL,
    PRIMARY KEY (order_id, line)
);

CREATE INDEX orders_customer ON orders (customer_id);
CREATE INDEX order_lines_product ON order_lines (product_id);

WITH
    first_names (place, name) AS (
        VALUES (0, 'Ada'), (1, 'Bruno'), (2, 'Chloe'), (3, 'Deniz'), (4, 'Emil'),
            (5, 'Fatma'), (6, 'Goran'), (7, 'Hana'), (8, 'Ines'), (9, 'Jonas')
    ),
    last_names (place, name) AS (
        VALUES (0, 'Acar'), (1, 'Berg'), (2, 'Costa'), (3, 'Dubois'), (4, 'Eriksen'),
            (5, 'Fischer'), (6, 'Garcia'), (7, 'Horvat'), (8, 'Ivanova'), (9, 'Jansen')
    ),
    cities (place, name) AS (VALUES (0, 'Istanbul'), (1, 'Berlin'), (2, 'Lisbon'), (3, 'Oslo'), (4, 'Zagreb'))
INSERT INTO customers
SELECT
    first_names.place * 10 + last_names.place + 1,
    first_names.name || ' ' || last_names.name,
    lower(first_names.name || '.' || last_names.name) || '@shop.example',
    cities.name,
    date('2025-01-01', '+' || ((first_names.place * 37 + last_names.place * 53) % 365) || ' days')
FROM first_names
JOIN last_names
JOIN cities ON cities.place = (first_names.place * 3 + last_names.place) % 5;

WITH
    kinds (place, name, category, price) AS (
        VALUES (0, 'mug', 'Kitchen', 900), (1, 'teapot', 'Kitchen', 3400), (2, 'bowl', 'Kitchen', 1500),
            (3, 'lamp', 'Living', 5900), (4, 'cushion', 'Living', 2400), (5, 'blanket', 'Living', 4900),
            (6, 'notebook', 'Desk', 700), (7, 'pen', 'Desk', 400), (8, 'tray', 'Desk', 1900),
            (9, 'clock', 'Desk', 3900)
    ),
    colours (place, name) AS (VALUES (0, 'Black'), (1, 'White'), (2, 'Blue'), (3, 'Red'))
INSERT INTO products
SELECT
    colours.place * 10 + kinds.place + 1,
    colours.name || ' ' || kinds.name,
    kinds.category,
    kinds.price + colours.place * 50,
    (kinds.place * 17 + colours.place * 29) % 80
FROM colours
JOIN kinds;

WITH RECURSIVE numbers (number) AS (SELECT 1 UNION ALL SELECT number + 1 FROM numbers WHERE number < 260)
INSERT INTO orders
SELECT
    number,
    (number * 37) % 100 + 1,
    CASE WHEN number > 245 THEN 'new' WHEN number > 225 THEN 'paid' WHEN number % 23 = 0 THEN 'returned' ELSE 'sent' END,
    datetime('2026-01-01 08:00', '+' || (number * 31) || ' hours')
FROM numbers;

WITH lines (line) AS (VALUES (1), (2), (3), (4))
INSERT INTO order_lines
SELECT orders.id, lines.line, products.id, (orders.id + lines.line) % 3 + 1, products.price_cents
FROM orders
JOIN lines ON lines.line <= orders.id % 4 + 1
JOIN products ON products.id = (orders.id * 7 + lines.line * 11) % 40 + 1;

COMMIT;
