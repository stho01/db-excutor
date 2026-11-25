CREATE SCHEMA shop;
SET search_path = shop;

CREATE TABLE customers (
    id    integer PRIMARY KEY,
    name  text NOT NULL,
    email text
);

CREATE TABLE orders (
    id          integer PRIMARY KEY,
    customer_id integer NOT NULL REFERENCES customers (id),
    total       numeric(10, 2) NOT NULL,
    note        text
);
CREATE INDEX orders_customer_idx ON orders (customer_id);

CREATE TABLE notes (
    id   serial PRIMARY KEY,
    body text
);

CREATE VIEW customer_totals AS
    SELECT c.name, sum(o.total) AS total
    FROM customers c JOIN orders o ON o.customer_id = c.id
    GROUP BY c.name;

INSERT INTO customers VALUES (1, 'Ada', 'ada@example.com'), (2, 'Bob', NULL), (3, 'Cy', '');
INSERT INTO orders VALUES (1, 1, 10.50, NULL), (2, 1, 3.00, 'gift'), (3, 2, 7.25, NULL);
